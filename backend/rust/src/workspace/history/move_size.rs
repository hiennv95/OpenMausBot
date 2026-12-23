use super::{Reads, error, projected_bot, sql};
use crate::workspace::CompanionRead;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omb_backend::bot_move_files::{MAX_BOT_FILES, moved_file_path, walks_into};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io;

const MAX_ENTRIES: usize = 500_000;

pub(super) async fn get(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let Some(id) = uri
        .path()
        .strip_prefix("/api/bot-moves/")
        .and_then(|path| path.strip_suffix("/size"))
        .filter(|id| segment_id(id, 128))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match super::move_state::authorize(&reads, &headers, &method, companion.is_some()) {
        Ok(true) => {
            if let Err(refusal) = super::move_state::require_one_owner(&reads, None).await {
                return *refusal;
            }
        }
        Ok(false) => {
            if let Err(refusal) = super::move_state::require_desktop_main(&reads, &headers, false) {
                return *refusal;
            }
        }
        Err(refusal) => return *refusal,
    }
    if method != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(lease) = reads.lease.try_lock_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let threads = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        let Some(bot) = projected_bot(&state.snapshot, id) else {
            return error(StatusCode::NOT_FOUND, "This bot is no longer here.");
        };
        bot.get("threadId")
            .into_iter()
            .chain(
                bot["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|task| task.get("threadId")),
            )
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<HashSet<_>>()
    };
    let id = id.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lease.ensure_current()?;
        let mut estimate = estimate_files(&lease.open_root()?, &id, MAX_BOT_FILES)?;
        let guard = reads
            .history
            .database
            .lock()
            .expect("message database lock");
        if let Some(db) = guard.as_ref() {
            let mut query =
                sql(db.prepare_cached("SELECT COUNT(*) FROM messages WHERE thread_id = ?1"))?;
            for id in threads {
                let count: u64 = sql(query.query_row([id], |row| row.get(0)))?;
                if count > 0 {
                    estimate.rows += count;
                    estimate.conversations += 1;
                }
            }
        }
        Ok::<_, io::Error>(estimate)
    })
    .await;
    match result {
        Ok(Ok(estimate)) => Json(estimate).into_response(),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not estimate this bot's move.",
        ),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    v: u8,
    bytes: u64,
    files: usize,
    conversations: usize,
    rows: u64,
    cap: usize,
    over_cap: bool,
}

fn estimate_files(root: &File, bot: &str, cap: usize) -> io::Result<Estimate> {
    let mut estimate = Estimate {
        v: 1,
        bytes: 0,
        files: 0,
        conversations: 0,
        rows: 0,
        cap,
        over_cap: false,
    };
    let mut entries = MAX_ENTRIES;
    for parent in ["workspaces", "task-workspaces"] {
        scan(
            root,
            &format!("{parent}/{bot}"),
            &mut entries,
            &mut estimate,
        )?;
    }
    Ok(estimate)
}

/// A folder that cannot be opened or listed counts as empty, and links on the way to it are followed;
/// links below it are never followed.
fn scan(
    root: &File,
    relative: &str,
    remaining: &mut usize,
    estimate: &mut Estimate,
) -> io::Result<()> {
    let Ok(dir) = openat(
        root,
        relative,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Ok(());
    };
    let Ok(listing) = Dir::new(dir) else {
        return Ok(());
    };
    let mut names = Vec::new();
    for entry in listing {
        let Ok(entry) = entry else {
            return Ok(());
        };
        if matches!(entry.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        if let Ok(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    for name in names {
        if estimate.over_cap {
            break;
        }
        if name == "node_modules" {
            continue;
        }
        let path = format!("{relative}/{name}");
        let Ok(stat) = statat(root, path.as_str(), AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory if walks_into(&path) => scan(root, &path, remaining, estimate)?,
            FileType::RegularFile if moved_file_path(&path) => {
                estimate.files += 1;
                estimate.bytes = estimate
                    .bytes
                    .checked_add(u64::try_from(stat.st_size).map_err(io::Error::other)?)
                    .ok_or(io::ErrorKind::FileTooLarge)?;
                estimate.over_cap = estimate.files > estimate.cap;
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn segment_id(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::ffi::OsStr;
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn excluded_entries_count_toward_the_scan_limit() {
        let workspace = tempfile::tempdir().unwrap();
        #[cfg(target_os = "linux")]
        let name = OsStr::from_bytes(b"\xff");
        #[cfg(not(target_os = "linux"))]
        let name = ".openmausbot-secrets";
        let folder = workspace.path().join("workspaces/test");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(name), b"data").unwrap();
        let root = File::open(workspace.path()).unwrap();
        let mut estimate = estimate_files(&root, "test", MAX_BOT_FILES).unwrap();
        let error = scan(&root, "workspaces/test", &mut 0, &mut estimate).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(estimate.files, 0);
    }
}
