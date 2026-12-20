use crate::desktop::FixturePeer;
use axum::body::Bytes;
#[cfg(unix)]
use omb_backend::companion::scrub;
use serde_json::{Map, Value};
#[cfg(unix)]
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CACHED_BYTES_PER_AUDIENCE: usize = 256 * 1024;

struct Encoded {
    bytes: Bytes,
    cursor_offset: usize,
    sequence: u64,
    expires_at: Option<f64>,
}

pub(super) struct Snapshot {
    projection: Map<String, Value>,
    desktop: Option<Encoded>,
    companion: Option<Encoded>,
}

impl Snapshot {
    pub(super) fn new(mut projection: Map<String, Value>) -> Self {
        projection.remove("cursor");
        Self {
            projection,
            desktop: None,
            companion: None,
        }
    }

    pub(super) fn with_message_limit(&self, limit: usize) -> Self {
        let projection = self.projection.iter().map(|(key, value)| {
            let value = match (key.as_str(), value.as_array()) {
                ("bots" | "groups", Some(conversations)) => Value::Array(
                    conversations
                        .iter()
                        .map(|item| limit_messages(item, limit))
                        .collect(),
                ),
                _ => value.clone(),
            };
            (key.clone(), value)
        });
        Self::new(projection.collect())
    }

    pub(super) fn encode(
        &mut self,
        peer: FixturePeer,
        sequence: u64,
        cursor: impl FnOnce() -> String,
    ) -> serde_json::Result<Bytes> {
        let cache = match peer {
            FixturePeer::Local => &mut self.desktop,
            FixturePeer::Companion => &mut self.companion,
        };
        if cache
            .as_ref()
            .and_then(|saved| saved.expires_at)
            .is_some_and(|at| at <= now_ms())
        {
            *cache = None;
        }
        if let Some(saved) = cache
            && saved.sequence == sequence
        {
            return Ok(saved.bytes.clone());
        }
        let cursor = cursor();
        let (mut encoded, cursor_offset, expires_at) = if let Some(saved) = cache.take() {
            let mut bytes = Vec::from(saved.bytes);
            bytes.truncate(saved.cursor_offset);
            bytes.reserve_exact(cursor.len() + 3);
            (bytes, saved.cursor_offset, saved.expires_at)
        } else {
            let now = now_ms();
            let (expired, expires_at) = self
                .projection
                .get("bots")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|bot| bot["tasks"].as_array().into_iter().flatten())
                .filter_map(snooze_deadline)
                .fold((false, None::<f64>), |(expired, next), at| {
                    if at <= now {
                        (true, next)
                    } else {
                        (expired, Some(next.map_or(at, |next| next.min(at))))
                    }
                });
            let mut bytes = if matches!(peer, FixturePeer::Local) && !expired {
                serde_json::to_vec(&self.projection)?
            } else {
                let mut fields = self.projection.clone();
                if expired && let Some(bots) = fields.get_mut("bots").and_then(Value::as_array_mut)
                {
                    for bot in bots {
                        expire_bot_snoozes(bot, now);
                    }
                }
                if matches!(peer, FixturePeer::Companion) {
                    if let Some(queues) = fields.get_mut("botQueuedMessages") {
                        *queues = super::companion_queues(queues);
                    }
                    let mut body = Value::Object(fields);
                    #[cfg(unix)]
                    scrub(&mut body);
                    serde_json::to_vec(&body)?
                } else {
                    serde_json::to_vec(&fields)?
                }
            };
            let nonempty = bytes.len() > 2;
            bytes.pop();
            if nonempty {
                bytes.push(b',');
            }
            bytes.extend_from_slice(br#""cursor":"#);
            let offset = bytes.len();
            (bytes, offset, expires_at)
        };
        serde_json::to_writer(&mut encoded, &cursor)?;
        encoded.push(b'}');
        if encoded.len() <= MAX_CACHED_BYTES_PER_AUDIENCE {
            if encoded.capacity() > MAX_CACHED_BYTES_PER_AUDIENCE {
                encoded.shrink_to_fit();
            }
            let bytes = Bytes::from(encoded);
            *cache = Some(Encoded {
                bytes: bytes.clone(),
                cursor_offset,
                sequence,
                expires_at,
            });
            return Ok(bytes);
        }
        Ok(Bytes::from(encoded))
    }
}

pub(super) fn limit_messages(item: &Value, limit: usize) -> Value {
    let mut output =
        if let (Some(fields), Some(messages)) = (item.as_object(), item["messages"].as_array()) {
            let start = messages.len().saturating_sub(limit);
            let mut shown: Map<_, _> = fields
                .iter()
                .filter(|(key, _)| key.as_str() != "messages")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            shown.insert("messages".into(), Value::Array(messages[start..].to_vec()));
            if start > 0 {
                shown.insert("hasMore".into(), Value::Bool(true));
            }
            Value::Object(shown)
        } else {
            item.clone()
        };
    expire_bot_snoozes(&mut output, now_ms());
    output
}

#[cfg(unix)]
pub(super) fn hold_bot_tail(bot: &mut Value, floor: usize) {
    let Some(rows) = bot["messages"].as_array() else {
        return;
    };
    if rows.len() <= floor {
        return;
    }
    let by_id: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| Some((row["id"].as_str()?, index)))
        .collect();
    let leaf = bot["activeLeafId"]
        .as_str()
        .and_then(|id| by_id.get(id))
        .copied();
    let mut branch = Vec::new();
    let mut on_branch = HashSet::new();
    let mut next = leaf;
    while let Some(index) = next.filter(|index| on_branch.insert(*index)) {
        branch.push(index);
        next = rows[index]["parentId"]
            .as_str()
            .and_then(|id| by_id.get(id))
            .copied();
    }
    if leaf.is_none() {
        branch.extend((0..rows.len()).rev());
    }
    let parents: HashSet<_> = rows
        .iter()
        .filter_map(|row| row["parentId"].as_str())
        .collect();
    let cursor = bot["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|task| task["threadId"] == bot["threadId"])
        .and_then(|task| task["lastReadMessageId"].as_str());
    let not_receipt = |row: &Value| {
        !matches!(
            row["kind"].as_str(),
            Some("digest" | "compaction" | "call" | "subagent")
        )
    };
    let previewable = |row: &Value| not_receipt(row) && row["kind"] != "screen";
    let on_path =
        |test: &dyn Fn(&Value) -> bool| branch.iter().copied().find(|&index| test(&rows[index]));
    let last_person = on_path(&person_line);
    let read_cursor = cursor.and_then(|id| on_path(&|row| row["id"] == id));
    let other_end = leaf.and_then(|_| {
        rows.iter().enumerate().position(|(index, row)| {
            !on_branch.contains(&index)
                && row["id"].as_str().is_some_and(|id| !parents.contains(id))
        })
    });
    let start = [
        on_path(&previewable),
        on_path(&|row| row["role"] == "user" || (previewable(row) && row["kind"] != "activity")),
        last_person.max(read_cursor),
        rows.iter().rposition(|row| row["role"] == "user"),
        rows.iter().rposition(|row| {
            row["kind"] == "activity" && super::projection::truthy(row.get("tool"))
        }),
        rows.iter().rposition(not_receipt),
        on_path(&not_receipt),
        leaf,
        other_end,
    ]
    .into_iter()
    .flatten()
    .fold(rows.len() - floor, usize::min);
    if start > 0 {
        bot["messages"]
            .as_array_mut()
            .expect("projected rows")
            .drain(..start);
        bot["hasMore"] = Value::Bool(true);
    }
}

#[cfg(unix)]
fn person_line(row: &Value) -> bool {
    if row["role"] != "user" {
        return false;
    }
    if let Some(name) = row["peerAsk"]["name"].as_str() {
        return name.is_empty();
    }
    static PEER_NOTE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let note = PEER_NOTE.get_or_init(|| regex::Regex::new(
        r"^\[(?:From @([^·\]]+?) \(bot\) · (?:message|assignment) · |(?:Message from|Delegated by|Thread opened by) @([^,\]]+), another bot in this OpenMausBot workspace)[^\]]*\]"
    ).expect("peer note pattern"));
    !row["text"]
        .as_str()
        .and_then(|text| note.captures(text))
        .is_some_and(|parts| {
            parts
                .get(1)
                .or_else(|| parts.get(2))
                .is_some_and(|name| !name.as_str().trim().is_empty())
        })
}

fn snooze_deadline(task: &Value) -> Option<f64> {
    task["snoozedUntil"].as_f64().filter(|at| *at > 0.0)
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}

#[cfg(unix)]
pub(super) fn expire_snooze(task: &mut Value) {
    expire_snooze_at(task, now_ms());
}

fn expire_snooze_at(task: &mut Value, now: f64) {
    if snooze_deadline(task).is_some_and(|at| at <= now)
        && let Some(fields) = task.as_object_mut()
    {
        fields.remove("snoozedUntil");
    }
}

fn expire_bot_snoozes(bot: &mut Value, now: f64) {
    if let Some(tasks) = bot.get_mut("tasks").and_then(Value::as_array_mut) {
        for task in tasks {
            expire_snooze_at(task, now);
        }
    }
}

impl Deref for Snapshot {
    type Target = Map<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.projection
    }
}

impl DerefMut for Snapshot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.desktop = None;
        self.companion = None;
        &mut self.projection
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cursor_changes_preserve_each_audience_projection() {
        let fields = serde_json::from_value(json!({
            "cursor": "stale",
            "bots": [{ "name": "Ada", "resumeCursors": { "private": "secret" } }],
        }))
        .unwrap();
        let mut snapshot = Snapshot::new(fields);
        for peer in [FixturePeer::Local, FixturePeer::Companion] {
            let first = snapshot.encode(peer, 9, || "fixture:9".to_owned()).unwrap();
            let next = snapshot
                .encode(peer, 10, || "fixture:10".to_owned())
                .unwrap();
            assert_eq!(
                next.as_ref()
                    .windows(8)
                    .filter(|key| *key == b"\"cursor\"")
                    .count(),
                1
            );
            let mut prior: Value = serde_json::from_slice(&first).unwrap();
            assert_eq!(prior["cursor"], "fixture:9");
            prior["cursor"] = json!("fixture:10");
            assert_eq!(serde_json::from_slice::<Value>(&next).unwrap(), prior);
        }
    }

    #[test]
    #[ignore = "snapshot encoding benchmark"]
    fn benchmark_cursor_only_snapshot_encoding() {
        use std::{hint::black_box, time::Instant};

        const READS: u64 = 1000;
        let messages: Vec<_> = (0..20)
            .map(|i| json!({ "id": i, "kind": "text", "role": "bot", "text": "A fixture response. ".repeat(10) }))
            .collect();
        let bots: Vec<_> = (0..32)
            .map(|id| json!({ "id": id, "name": "Fixture bot", "messages": messages }))
            .collect();
        let fields: Map<String, Value> =
            serde_json::from_value(json!({ "bots": bots, "groups": [], "botQueuedMessages": {} }))
                .unwrap();
        for peer in [FixturePeer::Local, FixturePeer::Companion] {
            let run = |reuse: bool| {
                let mut snapshot = Snapshot::new(fields.clone());
                let initial = snapshot.encode(peer, 0, || "bench:0".into()).unwrap();
                assert!((100_000..MAX_CACHED_BYTES_PER_AUDIENCE - 10).contains(&initial.len()));
                let start = Instant::now();
                for sequence in 1..=READS {
                    if !reuse {
                        snapshot.desktop = None;
                        snapshot.companion = None;
                    }
                    black_box(
                        snapshot
                            .encode(peer, sequence, || format!("bench:{sequence}"))
                            .unwrap(),
                    );
                }
                let elapsed = start.elapsed();
                let last = snapshot.encode(peer, READS, || unreachable!()).unwrap();
                let value: Value = serde_json::from_slice(&last).unwrap();
                assert_eq!(value["cursor"], format!("bench:{READS}"));
                (elapsed.as_nanos() as f64 / READS as f64, last)
            };
            let mut samples = Vec::new();
            for i in 0..7 {
                let (reencoded, reused) = if i % 2 == 0 {
                    (run(false), run(true))
                } else {
                    let reused = run(true);
                    (run(false), reused)
                };
                assert_eq!(reencoded.1, reused.1);
                samples.push((reencoded.0, reused.0));
            }
            println!(
                "{} {:?} ns/read (encode, reuse)",
                match peer {
                    FixturePeer::Local => "desktop",
                    FixturePeer::Companion => "companion",
                },
                samples
            );
        }
    }

    #[test]
    fn large_snapshots_are_served_without_retaining_the_encoded_body() {
        let fields = Map::from_iter([(
            "value".to_owned(),
            json!("x".repeat(MAX_CACHED_BYTES_PER_AUDIENCE)),
        )]);
        let mut snapshot = Snapshot::new(fields);
        for peer in [FixturePeer::Local, FixturePeer::Companion] {
            let first = snapshot.encode(peer, 0, || "fixture:0".to_owned()).unwrap();
            assert!(first.len() > MAX_CACHED_BYTES_PER_AUDIENCE);
        }
        assert!(snapshot.desktop.is_none());
        assert!(snapshot.companion.is_none());
    }
}
