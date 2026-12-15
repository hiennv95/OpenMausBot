use super::{Reads, error, projected_bot, sql};
use crate::workspace::{CompanionRead, folder};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rustix::fs::{AtFlags, Dir, FileType, Mode, openat, statat};
use rustix::io::Errno;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io;

const MAX_FILES: usize = 200_000;
const MAX_ENTRIES: usize = 500_000;
const MAX_DEPTH: usize = 128;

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
    if let Err(refusal) =
        super::move_state::require_desktop_main(&reads, &headers, companion.is_some())
    {
        return *refusal;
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
        let mut estimate = estimate_files(&lease.open_root()?, &id, MAX_FILES)?;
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

#[derive(Clone, Copy)]
enum Location {
    Workspace,
    ThreadFolders,
    Thread,
    Nested,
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
    for (name, location) in [
        ("workspaces", Location::Workspace),
        ("task-workspaces", Location::ThreadFolders),
    ] {
        if let Some(parent) = optional_dir(root, name)?
            && let Some(dir) = optional_dir(&parent, bot)?
        {
            scan(
                &dir,
                location,
                name.len() + 1 + bot.len(),
                0,
                &mut entries,
                &mut estimate,
            )?;
        }
    }
    Ok(estimate)
}

fn optional_dir(parent: &File, name: &str) -> io::Result<Option<File>> {
    match openat(parent, name, folder::DIR, Mode::empty()) {
        Ok(dir) => Ok(Some(File::from(dir))),
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn scan(
    dir: &File,
    location: Location,
    prefix: usize,
    depth: usize,
    remaining: &mut usize,
    estimate: &mut Estimate,
) -> io::Result<()> {
    if estimate.over_cap {
        return Ok(());
    }
    if depth >= MAX_DEPTH {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let filename = entry.file_name();
        if matches!(filename.to_bytes(), b"." | b"..") {
            continue;
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        let Ok(name) = filename.to_str() else {
            continue;
        };
        let length = prefix + 1 + name.encode_utf16().count();
        if length > 4096
            || !portable_component(name)
            || matches!(name, ".openmausbot-secrets" | "node_modules")
        {
            continue;
        }
        if matches!(location, Location::Workspace | Location::Thread)
            && matches!(name, ".claude" | ".agents" | ".grok")
            || matches!(location, Location::Workspace) && matches!(name, "skills" | "memory")
        {
            continue;
        }
        let Ok(stat) = statat(dir, filename, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                let next = match location {
                    Location::ThreadFolders if segment_id(name, 200) => Location::Thread,
                    Location::ThreadFolders => continue,
                    _ => Location::Nested,
                };
                if let Some(child) = optional_dir(dir, name)? {
                    scan(&child, next, length, depth + 1, remaining, estimate)?;
                }
            }
            FileType::RegularFile
                if !matches!(location, Location::ThreadFolders)
                    && !(matches!(location, Location::Workspace) && name == "MEMORY.md") =>
            {
                estimate.files += 1;
                let size = u64::try_from(stat.st_size).map_err(io::Error::other)?;
                estimate.bytes = estimate
                    .bytes
                    .checked_add(size)
                    .ok_or(io::ErrorKind::FileTooLarge)?;
                estimate.over_cap = estimate.files > estimate.cap;
            }
            _ => {}
        }
        if estimate.over_cap {
            break;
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

fn portable_component(name: &str) -> bool {
    if name.contains(['\\', ':']) || name.ends_with(['.', ' ']) {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !matches!(
        base.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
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
        std::fs::write(workspace.path().join(name), b"data").unwrap();
        let directory = File::open(workspace.path()).unwrap();
        let mut estimate = estimate_files(&directory, "test", MAX_FILES).unwrap();
        let error = scan(&directory, Location::Workspace, 0, 0, &mut 0, &mut estimate).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(estimate.files, 0);
    }
}
