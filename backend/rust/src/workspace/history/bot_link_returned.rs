//! The files a finished hand-off returns to the place that asked (pinned Node server/bot-link/link.ts `dispatchResult`):
//! a place that dials this one gets them by asking; one this place dials has them put there before its result goes.
use super::Reads;
use super::bot_link_local::facts;
use super::bot_link_run::Runs;
use omb_backend::bot_link::Read;
use omb_backend::bot_link::{dial, spool};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(5 * 60);
const NOT_SENT: &str = "\n\n(The files it attached could not be sent across.)";

/// What a frame says of each file, and where its bytes are.
pub(super) type Returned = Vec<(Value, PathBuf)>;

struct Way {
    files: Returned,
    /// The origin and sign-in this place dials, when it does.
    dialed: Option<(String, String)>,
}

fn cut(text: &str, units: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(units).collect::<Vec<_>>())
}

impl Runs {
    /// The files of hand-off `id` for the place `key`, while its result is not yet acknowledged.
    pub(super) fn returned(
        &self,
        reads: &Reads,
        lease: &WorkspaceLease,
        state: &Map<String, Value>,
        key: &str,
        id: &str,
    ) -> Returned {
        let Some(work) = state["work"].get(id).filter(|work| {
            work["peer"] == key && work["done"]["ok"] == true && work.get("ackedAt").is_none()
        }) else {
            return Vec::new();
        };
        let Some(child) = work["child"].as_str() else {
            return Vec::new();
        };
        let row = self.with_runtime(lease, |runtime| runtime.store().get(child));
        let Ok(Some(row)) = row else {
            return Vec::new();
        };
        reads
            .app
            .workspace
            .coordinator
            .returned_chips(lease.directory(), &row)
            .iter()
            .take(spool::FILES_MAX as usize)
            .map(|chip| {
                let text = |key: &str| chip[key].as_str().unwrap_or("");
                let path = PathBuf::from(text("path"));
                let bytes = std::fs::metadata(&path).map_or(0, |meta| meta.len());
                let meta = json!({
                    "name": cut(text("name"), 255), "mime": cut(text("mime"), 200),
                    "kind": text("kind"), "bytes": bytes,
                });
                (meta, path)
            })
            .collect()
    }

    pub(super) fn result_with_files(self: &Arc<Self>, key: &str, level: u8, frame: Value) {
        let id = frame["id"].as_str().unwrap_or("").to_owned();
        let turn = format!("{key}\0{id}");
        if !held(self).insert(turn.clone()) {
            return;
        }
        let (runs, key) = (self.clone(), key.to_owned());
        tokio::spawn(async move {
            runs.deliver(&key, level, &id, frame).await;
            held(&runs).remove(&turn);
        });
    }

    async fn way(self: &Arc<Self>, key: &str, id: &str) -> Option<Way> {
        let reads = self.reads()?;
        let lease = reads.lease.clone().lock_owned().await;
        let (runs, key, id) = (self.clone(), key.to_owned(), id.to_owned());
        tokio::task::spawn_blocking(move || {
            let Read::Link(state) = facts(&reads, &lease).ok()?.state else {
                return None;
            };
            let link = &state["links"][&key];
            let dialed = link["origin"]
                .as_str()
                .zip(link["token"].as_str())
                .map(|(origin, token)| (origin.to_owned(), token.to_owned()));
            Some(Way {
                files: runs.returned(&reads, &lease, &state, &key, &id),
                dialed,
            })
        })
        .await
        .ok()?
    }

    async fn deliver(self: &Arc<Self>, key: &str, level: u8, id: &str, mut frame: Value) {
        let mut wait = FIRST_RETRY;
        loop {
            let Some(way) = self.way(key, id).await else {
                // The link could not be read: the words go, as for a result with no files.
                break;
            };
            if way.files.is_empty() {
                break;
            }
            let metas = Value::Array(way.files.iter().map(|(meta, _)| meta.clone()).collect());
            let Some((origin, token)) = way.dialed else {
                frame["files"] = metas;
                break;
            };
            match put(&origin, &token, id, &way.files).await {
                Ok(()) => {
                    frame["files"] = metas;
                    break;
                }
                Err(dial::FileRefused::Gone) => {
                    let words = format!("{}{NOT_SENT}", frame["text"].as_str().unwrap_or(""));
                    frame["text"] = json!(words);
                    break;
                }
                Err(dial::FileRefused::Later) => {
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(LAST_RETRY);
                }
            }
        }
        if let Some(reads) = self.reads() {
            reads.link.queue(key, level, frame);
        }
    }
}

fn held(runs: &Runs) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
    runs.pushing
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn put(
    origin: &str,
    token: &str,
    id: &str,
    files: &Returned,
) -> Result<(), dial::FileRefused> {
    for (index, (meta, path)) in files.iter().enumerate() {
        let name = meta["name"].as_str().unwrap_or("");
        let bytes = meta["bytes"].as_u64().unwrap_or(0);
        if dial::holds(origin, token, (id, index, name), bytes).await? {
            continue;
        }
        let path = path.clone();
        let body = tokio::task::spawn_blocking(move || std::fs::read(path))
            .await
            .map_err(|_| dial::FileRefused::Later)?
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => dial::FileRefused::Gone,
                _ => dial::FileRefused::Later,
            })?;
        dial::push(origin, token, (id, index, name), body).await?;
    }
    Ok(())
}
