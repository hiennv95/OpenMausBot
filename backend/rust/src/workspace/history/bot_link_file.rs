//! `GET` and `PUT /api/bot-link/file`, the accepting side (pinned Node server/routes/bot-link.ts:402-430,
//! bot-link/link.ts `holds`, `incoming`, `outgoingFile`, link-files.ts): the bytes of the files a hand-off carries cross
//! apart from its frame. This place runs no work for another place yet, so it keeps what a place puts only until the
//! hand-off's frame comes and is refused, and has nothing to give back.
use super::bot_link_local::{Facts, LINK_OFF, ends_when_shared, forbidden, with_lease};
use super::{Reads, error};
use axum::Json;
use axum::body::Body;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use omb_backend::bot_link::{self, Read, spool};
use serde_json::json;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(super) struct Ask {
    id: String,
    sent: bool,
    index: i64,
    name: String,
    probe: bool,
    bytes: f64,
}

fn query(uri: &Uri, key: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

pub(super) fn ask(uri: &Uri) -> Option<Ask> {
    let id = query(uri, "id").unwrap_or_default();
    let way = query(uri, "way");
    let index = match query(uri, "index").as_deref().map(str::trim) {
        None | Some("") => 0.0,
        Some(text) => text.parse::<f64>().ok()?,
    };
    let name = query(uri, "name").unwrap_or_default();
    let sent = match way.as_deref() {
        Some("sent") => true,
        Some("returned") => false,
        _ => return None,
    };
    if id.is_empty()
        || id.encode_utf16().count() > 200
        || index.fract() != 0.0
        || name.is_empty()
        || name.encode_utf16().count() > 255
    {
        return None;
    }
    Some(Ask {
        id,
        sent,
        index: index as i64,
        name,
        probe: query(uri, "probe").is_some(),
        bytes: match query(uri, "bytes").as_deref().map(str::trim) {
            None | Some("") => 0.0,
            Some(text) => text.parse::<f64>().unwrap_or(f64::NAN),
        },
    })
}

fn place(root: &Path, key: &str, ask: &Ask) -> PathBuf {
    root.join(spool::DIRECTORY)
        .join(spool::folder(key, &ask.id))
}

/// The bytes that came ahead of one hand-off go.
pub(super) fn remove_folder(root: &Path, key: &str, id: &str) {
    let _ = fs::remove_dir_all(root.join(spool::DIRECTORY).join(spool::folder(key, id)));
}

/// A place's bytes that waited for it go (all of them when none is named).
pub(super) fn remove_spool(root: &Path, key: Option<&str>) {
    let spool = root.join(spool::DIRECTORY);
    let Some(key) = key else {
        let _ = fs::remove_dir_all(spool);
        return;
    };
    let start = format!("{}-", spool::tag(key));
    if start == "other-" {
        return;
    }
    let Ok(entries) = fs::read_dir(spool) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&start) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn size_of(path: &Path) -> (f64, u64) {
    let at_of = |meta: &fs::Metadata| {
        meta.modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |at| at.as_secs_f64() * 1000.0)
    };
    let mut newest = 0.0_f64;
    let mut bytes = 0;
    let mut stack = vec![path.to_owned()];
    while let Some(next) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&next) else {
            continue;
        };
        if meta.is_dir() {
            stack.extend(
                fs::read_dir(&next)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path()),
            );
        } else {
            bytes += meta.len();
            newest = newest.max(at_of(&meta));
        }
    }
    if newest == 0.0 {
        newest = fs::symlink_metadata(path).map_or(0.0, |meta| at_of(&meta));
    }
    (newest, bytes)
}

/// Bytes left behind by hand-offs that never came to be stored: the old go, and a place's oldest go while that place's
/// are too many.
pub(super) fn sweep(root: &Path, now: u64) {
    let Ok(entries) = fs::read_dir(root.join(spool::DIRECTORY)) else {
        return;
    };
    let mut found: Vec<(String, f64, u64, PathBuf)> = entries
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (at, bytes) = size_of(&entry.path());
            let tag = name.split('-').next().unwrap_or("").to_owned();
            (tag, at, bytes, entry.path())
        })
        .collect();
    let mut totals = std::collections::HashMap::<String, u64>::new();
    for (tag, _, bytes, _) in &found {
        *totals.entry(tag.clone()).or_default() += bytes;
    }
    found.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (tag, at, bytes, path) in found {
        let total = totals.get(&tag).copied().unwrap_or(0);
        if spool::goes(now as f64 - at, total) {
            let _ = fs::remove_dir_all(path);
            totals.insert(tag, total.saturating_sub(bytes));
        }
    }
}

enum Plan {
    Over(Response),
    Probe(bool),
    Missing,
    Put(PathBuf),
    Send(PathBuf),
}

fn plan(
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    reads: &Reads,
    facts: Facts,
    session: &str,
    method: &Method,
    ask: &Ask,
) -> io::Result<Plan> {
    let Read::Link(state) = &facts.state else {
        return Ok(Plan::Over(forbidden(LINK_OFF)));
    };
    let Some(key) = bot_link::peer_of_session(state, session) else {
        return Ok(Plan::Over(forbidden(LINK_OFF)));
    };
    if let Some(refused) = ends_when_shared(reads, lease, &facts)? {
        return Ok(Plan::Over(refused));
    }
    reads.link.touch(&key);
    let root = lease.directory();
    let here = place(root, &key, ask);
    let known = state["work"].get(&ask.id).is_some();
    if *method == Method::GET && ask.probe {
        if !ask.sent || known {
            let _ = fs::remove_dir_all(&here);
            return Ok(Plan::Probe(true));
        }
        let kept = fs::metadata(
            here.join("sent")
                .join(spool::file_name(ask.index, &ask.name)),
        )
        .is_ok_and(|meta| ask.bytes == meta.len() as f64);
        return Ok(Plan::Probe(kept));
    }
    if *method == Method::GET {
        let file = (!ask.sent)
            .then(|| usize::try_from(ask.index).ok())
            .flatten()
            .and_then(|index| {
                let files = reads
                    .app
                    .workspace
                    .runs
                    .returned(reads, lease, state, &key, &ask.id);
                files.into_iter().nth(index)
            });
        return Ok(match file {
            Some((_, path)) if path.is_file() => Plan::Send(path),
            _ => Plan::Missing,
        });
    }
    if *method != Method::PUT {
        return Ok(Plan::Over(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
        )));
    }
    if ask.index < 0 || ask.index >= spool::FILES_MAX || !ask.sent || known {
        return Ok(Plan::Over(error(
            StatusCode::CONFLICT,
            "that file is not wanted here any more",
        )));
    }
    let way = here.join("sent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&way)?;
    Ok(Plan::Put(way.join(spool::file_name(ask.index, &ask.name))))
}

async fn send(path: PathBuf) -> Response {
    match tokio::task::spawn_blocking(move || fs::read(path)).await {
        Ok(Ok(bytes)) => (
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        _ => error(StatusCode::NOT_FOUND, "that file is no longer kept"),
    }
}

/// A file that did not arrive whole goes, also when the client hangs up and the handler is dropped.
struct Partial(Option<PathBuf>);

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) async fn serve(
    reads: &Reads,
    session: String,
    method: Method,
    uri: &Uri,
    body: Body,
) -> Response {
    let Some(ask) = ask(uri) else {
        return error(StatusCode::BAD_REQUEST, "send id, way, index and name");
    };
    let (asked, own, how) = (reads.clone(), session, method.clone());
    let planned = with_lease(reads, move |lease, facts| {
        plan(lease, &asked, facts, &own, &how, &ask)
    })
    .await;
    let target = match planned {
        Ok(Plan::Over(response)) => return response,
        Ok(Plan::Probe(have)) => return Json(json!({"have": have})).into_response(),
        Ok(Plan::Missing) => {
            return error(StatusCode::NOT_FOUND, "that file is no longer kept");
        }
        Ok(Plan::Put(path)) => path,
        Ok(Plan::Send(path)) => return send(path).await,
        Err(refusal) => return *refusal,
    };
    let opened = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&target);
    let Ok(mut file) = opened else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "that file could not be kept",
        );
    };
    let mut partial = Partial(Some(target));
    let mut taken: u64 = 0;
    let mut stream = body.into_data_stream();
    let failed = loop {
        match stream.next().await {
            None => break None,
            Some(Err(_)) => break Some(StatusCode::BAD_REQUEST),
            Some(Ok(chunk)) => {
                taken += chunk.len() as u64;
                if taken > spool::FILE_MAX_BYTES {
                    break Some(StatusCode::PAYLOAD_TOO_LARGE);
                }
                if file.write_all(&chunk).is_err() {
                    break Some(StatusCode::BAD_REQUEST);
                }
            }
        }
    };
    drop(file);
    match failed {
        None => {
            partial.0 = None;
            Json(json!({"ok": true})).into_response()
        }
        Some(status) => {
            drop(partial);
            if status == StatusCode::PAYLOAD_TOO_LARGE {
                error(status, "a file may be at most 100 MB")
            } else {
                error(status, "the file did not arrive whole")
            }
        }
    }
}
