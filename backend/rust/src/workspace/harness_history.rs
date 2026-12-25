use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(all(unix, feature = "companion-direct"))]
use std::sync::Arc;
use std::sync::Weak;

use omb_backend::harness_mcp::{
    HistorySource, Hit, Message, Range, Refusal, Room, RoomList, Scope, peer_author, tidy_snippet,
};
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;

use super::Workspace;
use super::history::open_reader;

pub(super) const PLACES_FILE: &str = "places-elsewhere.json";
const SNIPPET_TOKENS: usize = 48;
const PEER_NOTE_HEAD_CHARS: usize = 160;
const RECENT_HEAD_CHARS: usize = 240;
const UNREADABLE: &str = "The conversation history could not be read, so no answer is given";
const NO_INDEX: &str = "The message search index is missing or damaged, so earlier conversations cannot be searched. Restart OpenMausBot to rebuild it";

pub(crate) struct WorkspaceHistory {
    pub workspace: Weak<Workspace>,
    pub directory: PathBuf,
    #[cfg(all(unix, feature = "companion-direct"))]
    pub memory: Arc<super::wired::MemoryIndexing>,
}

fn title(task: &Value) -> Option<String> {
    task.get("title").and_then(Value::as_str).map(str::to_owned)
}

fn plain_audience(bot: &Value) -> bool {
    matches!(bot.get("visibility"), None | Some(Value::Null)) || bot["visibility"] == "everyone"
}

impl WorkspaceHistory {
    fn reader(&self) -> Result<Option<Connection>, Refusal> {
        open_reader(&self.directory).map_err(|_| Refusal::Unavailable(UNREADABLE))
    }

    fn search(
        &self,
        sql: &str,
        values: Vec<rusqlite::types::Value>,
        digest_rows: bool,
    ) -> Result<Vec<Hit>, Refusal> {
        let Some(db) = self.reader()? else {
            return Ok(Vec::new());
        };
        let failed = |error: rusqlite::Error| {
            let missing = matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            ) || error.to_string().contains("no such table");
            Refusal::Unavailable(if missing { NO_INDEX } else { UNREADABLE })
        };
        let mut statement = db.prepare(sql).map_err(failed)?;
        let rows = statement
            .query_map(params_from_iter(values), |row| {
                let head: String = row.get("head")?;
                let peer_name: Option<String> = row.get("peer_name")?;
                let (snippet, digest) = if digest_rows {
                    (
                        tidy_snippet(&row.get::<_, String>("snippet")?),
                        row.get::<_, String>("kind")? == "digest",
                    )
                } else {
                    (recent_snippet(&head), false)
                };
                let from: Option<String> = row.get("from_name")?;
                let peer = peer_name
                    .or_else(|| peer_author(&head))
                    .filter(|peer| !peer.is_empty());
                Ok(Hit {
                    thread_id: row.get("thread_id")?,
                    message_id: row.get("id")?,
                    at: row.get("at")?,
                    role: row.get("role")?,
                    digest,
                    snippet,
                    from: from.filter(|from| !from.is_empty()),
                    peer,
                })
            })
            .map_err(failed)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(failed)
    }
}

/// The first 240 units of a message with its whitespace folded, and an ellipsis when more followed.
fn recent_snippet(head: &str) -> String {
    let folded = tidy_snippet(head);
    let units: Vec<u16> = folded.encode_utf16().collect();
    if units.len() > RECENT_HEAD_CHARS {
        format!("{}…", String::from_utf16_lossy(&units[..RECENT_HEAD_CHARS]))
    } else {
        folded
    }
}

fn window(range: Range, column: &str, values: &mut Vec<rusqlite::types::Value>) -> String {
    let mut sql = String::new();
    for (bound, operator) in [(range.since, ">="), (range.until, "<=")] {
        if let Some(bound) = bound {
            sql.push_str(&format!(" AND {column} {operator} ?"));
            values.push(bound.into());
        }
    }
    sql
}

/// `roomSetupPending`: a marker was written, neither is set, and nothing has been said yet.
pub(super) fn setup_pending(group: &Value, db: Option<&Connection>) -> Result<bool, Refusal> {
    let marked = group.get("setupCompletedAt").is_some() || group.get("setupSkippedAt").is_some();
    let unset = |key: &str| group.get(key).is_none_or(Value::is_null);
    if !marked || !unset("setupCompletedAt") || !unset("setupSkippedAt") {
        return Ok(false);
    }
    let Some(db) = db else {
        return Ok(true);
    };
    db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM messages WHERE thread_id = ?)",
        [group["threadId"].as_str().unwrap_or_default()],
        |row| row.get(0),
    )
    .map_err(|_| Refusal::Unavailable(UNREADABLE))
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

/// `connectorThread`: the bot exists and the conversation is its own, a task of its own or a room it is in.
fn sender<'a>(
    bots: &'a [Value],
    groups: &[Value],
    bot_id: &str,
    thread_id: &str,
) -> Result<&'a Value, Refusal> {
    let Some(from) = bots.iter().find(|bot| bot["id"] == bot_id) else {
        return Err(Refusal::Forbidden("unknown sender"));
    };
    let tasks_of = |record: &Value| record["tasks"].as_array().cloned().unwrap_or_default();
    let owns_thread = from["threadId"] == thread_id
        || tasks_of(from)
            .iter()
            .any(|task| task["threadId"] == thread_id);
    let in_member_room = groups.iter().any(|group| {
        (group["threadId"] == thread_id
            || tasks_of(group)
                .iter()
                .any(|task| task["threadId"] == thread_id))
            && group["memberIds"]
                .as_array()
                .is_some_and(|members| members.iter().any(|member| member == bot_id))
    });
    if !owns_thread && !in_member_room {
        return Err(Refusal::Forbidden(
            "source conversation does not belong to sender",
        ));
    }
    Ok(from)
}

impl HistorySource for WorkspaceHistory {
    #[cfg(all(unix, feature = "companion-direct"))]
    fn memory_recall(
        &self,
        bot_id: &str,
        _thread_id: &str,
        fts: &str,
        limit: usize,
    ) -> Result<Vec<Value>, Refusal> {
        let workspace = self
            .workspace
            .upgrade()
            .ok_or(Refusal::Unavailable(UNREADABLE))?;
        self.memory.recall(&workspace, bot_id, fts, limit)
    }

    /// Pinned Node answers `[]` from a missing or unreadable team-memory file; accepted notes are not searched here.
    fn team_hits(&self, _bot_id: &str) -> Result<Vec<Value>, Refusal> {
        let accepted = std::fs::read(self.directory.join("team-memory.json"))
            .ok()
            .and_then(|bytes| omb_backend::json_input::from_slice::<Value>(&bytes).ok())
            .and_then(|file| {
                file["sections"].as_object().map(|sections| {
                    sections.values().any(|entries| {
                        entries.as_array().is_some_and(|entries| {
                            entries.iter().any(|entry| entry["status"] == "accepted")
                        })
                    })
                })
            })
            .unwrap_or(false);
        if accepted {
            return Err(Refusal::Unsupported(
                "searching the team's accepted notes".into(),
            ));
        }
        Ok(Vec::new())
    }

    fn scope(&self, bot_id: &str, thread_id: &str) -> Result<Scope, Refusal> {
        let workspace = self
            .workspace
            .upgrade()
            .ok_or(Refusal::Unavailable(UNREADABLE))?;
        let state = workspace.state.lock().expect("workspace lock");
        let list = |key: &str| {
            state
                .snapshot
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let (bots, groups) = (list("bots"), list("groups"));
        let from = sender(bots, groups, bot_id, thread_id)?;
        let tasks_of = |record: &Value| record["tasks"].as_array().cloned().unwrap_or_default();
        let room_of_thread = groups.iter().find(|group| {
            group["threadId"] == thread_id
                || tasks_of(group)
                    .iter()
                    .any(|task| task["threadId"] == thread_id)
        });
        let mut rooms = BTreeMap::new();
        for group in groups {
            let members: Vec<&Value> = group["memberIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| bots.iter().find(|bot| bot["id"] == *id))
                .collect();
            if !group["memberIds"]
                .as_array()
                .is_some_and(|members| members.iter().any(|member| member == bot_id))
            {
                continue;
            }
            if group
                .get("audienceFloor")
                .is_some_and(|floor| !floor.is_null())
                || !plain_audience(from)
                || !members.iter().all(|member| plain_audience(member))
            {
                return Err(Refusal::Unsupported(
                    "recall across rooms with restricted audiences".into(),
                ));
            }
            let tasks = tasks_of(group);
            let room = || Room {
                name: group["name"].as_str().unwrap_or_default().to_owned(),
                tasks: tasks
                    .iter()
                    .filter_map(|task| Some((task["threadId"].as_str()?.to_owned(), title(task))))
                    .collect(),
            };
            let room_threads = std::iter::once(&group["threadId"])
                .chain(tasks.iter().map(|task| &task["threadId"]))
                .filter_map(Value::as_str);
            for id in room_threads {
                rooms.insert(id.to_owned(), room());
            }
        }
        let confined = |task: &Value| {
            task["botApi"] == true || task.get("routineRunId").is_some_and(|id| !id.is_null())
        };
        let own_tasks = tasks_of(from);
        let mut own_threads: Vec<String> = Vec::new();
        for id in std::iter::once(&from["threadId"])
            .chain(
                own_tasks
                    .iter()
                    .filter(|task| !confined(task))
                    .map(|task| &task["threadId"]),
            )
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .chain(rooms.keys().cloned())
        {
            if !own_threads.contains(&id)
                && !own_tasks
                    .iter()
                    .any(|task| task["threadId"] == id.as_str() && confined(task))
            {
                own_threads.push(id);
            }
        }
        Ok(Scope {
            memory_enabled: from["memoryEnabled"] != false,
            in_room: room_of_thread.is_some(),
            own_threads,
            rooms,
            tasks: own_tasks
                .iter()
                .filter_map(|task| Some((task["threadId"].as_str()?.to_owned(), title(task)?)))
                .collect(),
        })
    }

    fn rooms(&self, bot_id: &str, thread_id: &str) -> Result<RoomList, Refusal> {
        let workspace = self
            .workspace
            .upgrade()
            .ok_or(Refusal::Unavailable(UNREADABLE))?;
        let (bots, groups) = {
            let state = workspace.state.lock().expect("workspace lock");
            let list = |key: &str| {
                state
                    .snapshot
                    .get(key)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            };
            (list("bots"), list("groups"))
        };
        sender(&bots, &groups, bot_id, thread_id)?;
        match std::fs::symlink_metadata(self.directory.join(PLACES_FILE)) {
            Ok(_) => {
                return Err(Refusal::Unsupported(
                    "the note of the person's other places that a room list carries".into(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Refusal::Unavailable(UNREADABLE)),
        }
        let db = self.reader()?;
        let mut out = RoomList::default();
        for group in &groups {
            let member = group["memberIds"]
                .as_array()
                .is_some_and(|members| members.iter().any(|member| member == bot_id));
            if group["dm"] == true || !member {
                continue;
            }
            let name = group["name"].as_str().unwrap_or_default().to_owned();
            if setup_pending(group, db.as_ref())? {
                out.unpostable.push((
                    name,
                    "that room is still being set up — it cannot receive messages yet".into(),
                ));
                continue;
            }
            let members = group["memberIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| bots.iter().find(|bot| bot["id"] == *id))
                .map(|bot| bot["name"].as_str().unwrap_or_default().to_owned())
                .collect();
            let id = group["id"].as_str().unwrap_or_default().to_owned();
            out.rooms.push((id, name, members));
        }
        Ok(out)
    }

    fn recall(
        &self,
        fts: &str,
        threads: &[String],
        limit: usize,
        range: Range,
    ) -> Result<Vec<Hit>, Refusal> {
        if threads.is_empty() {
            return Ok(Vec::new());
        }
        let mut values: Vec<rusqlite::types::Value> = vec![fts.to_owned().into()];
        values.extend(threads.iter().map(|id| id.clone().into()));
        let window = window(range, "m.at", &mut values);
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT m.thread_id, m.id, m.at, m.role, m.kind, json_extract(m.json, '$.from.name') AS from_name, \
             json_extract(m.json, '$.peerAsk.name') AS peer_name, substr(m.text, 1, {PEER_NOTE_HEAD_CHARS}) AS head, \
             snippet(messages_fts, 0, '[', ']', '…', {SNIPPET_TOKENS}) AS snippet \
             FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid \
             WHERE messages_fts MATCH ? AND m.kind IN ('text', 'digest') AND m.thread_id IN ({}){window} \
             ORDER BY (m.kind = 'digest'), bm25(messages_fts), m.at DESC LIMIT ?",
            marks(threads.len())
        );
        self.search(&sql, values, true)
    }

    fn recent(&self, threads: &[String], range: Range, limit: usize) -> Result<Vec<Hit>, Refusal> {
        if threads.is_empty() {
            return Ok(Vec::new());
        }
        let mut values: Vec<rusqlite::types::Value> =
            threads.iter().map(|id| id.clone().into()).collect();
        let window = window(range, "m.at", &mut values);
        values.push((limit as i64).into());
        let sql = format!(
            "SELECT m.thread_id, m.id, m.at, m.role, json_extract(m.json, '$.from.name') AS from_name, \
             json_extract(m.json, '$.peerAsk.name') AS peer_name, substr(m.text, 1, {RECENT_HEAD_CHARS}) AS head \
             FROM messages m WHERE m.kind = 'text' AND m.text IS NOT NULL AND m.thread_id IN ({}){window} \
             ORDER BY m.at DESC LIMIT ?",
            marks(threads.len())
        );
        self.search(&sql, values, false)
    }

    fn read(&self, thread_id: &str, message_id: &str) -> Result<Option<Message>, Refusal> {
        let Some(db) = self.reader()? else {
            return Ok(None);
        };
        let row = db.query_row(
            "SELECT at, role, text, json_extract(json, '$.from.name') AS from_name, \
             json_extract(json, '$.peerAsk.name') AS peer_name FROM messages \
             WHERE thread_id = ? AND id = ? AND kind IN ('text', 'digest') AND text IS NOT NULL",
            [thread_id, message_id],
            |row| {
                let text: String = row.get("text")?;
                let peer_name: Option<String> = row.get("peer_name")?;
                let from: Option<String> = row.get("from_name")?;
                Ok(Message {
                    at: row.get("at")?,
                    role: row.get("role")?,
                    from: from.filter(|from| !from.is_empty()),
                    peer: peer_name
                        .or_else(|| peer_author(&text))
                        .filter(|peer| !peer.is_empty()),
                    text,
                })
            },
        );
        match row {
            Ok(message) => Ok(Some(message)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(_) => Err(Refusal::Unavailable(UNREADABLE)),
        }
    }
}
