//! Reading browser step evidence as pinned Node serves it (routes/browser-evidence.ts, browser-evidence.ts):
//! `GET /api/threads/<id>/evidence`, `GET /api/threads/<id>/evidence.tar` and
//! `GET /api/threads/<id>/evidence/<turn>/step-<n>.jpg`. Files live in `evidence/<thread>/<turn>/` in the data folder;
//! nothing here writes them, and no symbolic link inside the store is followed.
use super::read_grant::{ReadGrant, caller};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use futures_util::stream;
use omb_backend::registry::{Part, ReadError, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

const ROOT: &str = "evidence";
const STEPS_FILE: &str = "steps.jsonl";
/// Pinned Node stops step lines at 50 MB a conversation; a larger file is not one it wrote.
const MAX_STEPS_FILE: usize = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
const BLOCK: usize = 512;
const QUERY_ERROR: &str = "generation, after and limit must be a turn id, a step number and 1-500";

#[derive(Clone)]
struct Evidence {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/threads/{id}/evidence", any(serve))
        .route("/api/threads/{id}/evidence.tar", any(serve))
        .route("/api/threads/{id}/evidence/{run}/{step}", any(serve))
        .with_state(Evidence { desktop, lease })
}

fn error(status: StatusCode, text: &str) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(json!({ "error": text })),
    )
        .into_response()
}

/// `/^[\w-]+$/` and, in the store, at most 128 of them.
fn word(text: &str, most: usize) -> bool {
    !text.is_empty()
        && text.len() <= most
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Pinned Node's `GENERATION`: `/^[A-Za-z0-9-]{8,64}$/`.
fn generation(text: &str) -> bool {
    (8..=64).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Pinned Node's `IMAGE_FILE`: `/^step-\d{6,12}\.jpg$/`.
fn image_name(text: &str) -> bool {
    text.strip_prefix("step-")
        .and_then(|rest| rest.strip_suffix(".jpg"))
        .is_some_and(|digits| {
            (6..=12).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

enum Target<'a> {
    List(&'a str),
    Tar(&'a str),
    Image(&'a str, &'a str, &'a str),
}

/// The route pinned Node's patterns match, or none (the request then falls through to "no route").
fn target(path: &str) -> Option<Target<'_>> {
    let rest = path.strip_prefix("/api/threads/")?;
    let (thread, rest) = rest.split_once('/')?;
    if !word(thread, usize::MAX) {
        return None;
    }
    match rest {
        "evidence" => Some(Target::List(thread)),
        "evidence.tar" => Some(Target::Tar(thread)),
        _ => {
            let (run, step) = rest.strip_prefix("evidence/")?.split_once('/')?;
            (generation(run) && image_name(step)).then_some(Target::Image(thread, run, step))
        }
    }
}

/// Pinned Node's `count`: absent, a whole number in range, or wrong (`Err`).
fn count(value: Option<&str>, min: u64, max: u64) -> Result<Option<u64>, ()> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty() || value.len() > 12 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    let number: u64 = value.parse().map_err(|_| ())?;
    if (min..=max).contains(&number) {
        Ok(Some(number))
    } else {
        Err(())
    }
}

/// `URLSearchParams.get`: the first value of a name.
fn first(query: Option<&str>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn records(lease: &WorkspaceLease, part: Part) -> io::Result<Value> {
    match read_leased_part(lease, part) {
        Ok(records) => Ok(records),
        Err(ReadError::File(error)) if error.kind() == io::ErrorKind::NotFound => Ok(json!([])),
        Err(_) => Err(io::Error::other("roster")),
    }
}

/// The bots and rooms, as the member filter reads them.
fn roster(lease: &WorkspaceLease) -> io::Result<Map<String, Value>> {
    let mut roster = Map::new();
    roster.insert("bots".into(), records(lease, Part::Bots)?);
    roster.insert("groups".into(), records(lease, Part::Rooms)?);
    Ok(roster)
}

/// Pinned Node's `threadOwner`: a bot or room holds the conversation as its own or as one of its tasks.
fn owned(roster: &Map<String, Value>, thread: &str) -> bool {
    ["bots", "groups"]
        .iter()
        .filter_map(|key| roster.get(*key).and_then(Value::as_array))
        .flatten()
        .any(|record| {
            record["threadId"] == thread
                || record["tasks"]
                    .as_array()
                    .is_some_and(|tasks| tasks.iter().any(|task| task["threadId"] == thread))
        })
}

fn open_dir(dir: &File, name: &str) -> Option<File> {
    openat(dir, name, folder::DIR, Mode::empty())
        .ok()
        .map(File::from)
}

/// A regular file in the store, never through a link.
fn open_file(dir: &File, name: &str) -> Option<File> {
    let file = File::from(
        openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    file.metadata().ok()?.is_file().then_some(file)
}

/// The conversation's folder in the store, if there is one.
fn thread_dir(lease: &WorkspaceLease, thread: &str) -> io::Result<Option<File>> {
    if !word(thread, 128) {
        return Ok(None);
    }
    let root = lease.open_root()?;
    Ok(open_dir(&root, ROOT).and_then(|evidence| open_dir(&evidence, thread)))
}

/// The turn folders of a conversation, in name order.
fn generations(thread: &File) -> Vec<String> {
    let Ok(entries) = Dir::read_from(thread) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().ok().map(str::to_owned))
        .filter(|name| name != "." && name != "..")
        .filter(|name| {
            statat(thread, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory)
        })
        .collect();
    names.sort();
    names
}

/// Pinned Node's `readSteps`: every JSON line of each turn's `steps.jsonl` that names its own turn and a step number,
/// by step.
fn read_steps(thread: &File, only: Option<&str>) -> Vec<Map<String, Value>> {
    let names = match only {
        Some(name) if generation(name) => vec![name.to_owned()],
        Some(_) => Vec::new(),
        None => generations(thread),
    };
    let mut steps = Vec::new();
    for name in names {
        let Some(bytes) = open_dir(thread, &name)
            .and_then(|turn| open_file(&turn, STEPS_FILE))
            .and_then(|file| folder::read_file(file, MAX_STEPS_FILE).ok())
        else {
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).split('\n') {
            if line.is_empty() {
                continue;
            }
            let Ok(Value::Object(step)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if step.get("step").is_some_and(Value::is_number)
                && step.get("generation").and_then(Value::as_str) == Some(name.as_str())
            {
                steps.push(step);
            }
        }
    }
    steps.sort_by(|a, b| {
        let number = |step: &Map<String, Value>| step["step"].as_f64().unwrap_or(0.0);
        number(a).total_cmp(&number(b))
    });
    steps
}

/// The screenshot a step names, opened, if it is a well-formed name of a regular file in the store.
fn image_file(thread: &File, run: &str, name: &str) -> Option<File> {
    if !generation(run) || !image_name(name) {
        return None;
    }
    open_dir(thread, run).and_then(|turn| open_file(&turn, name))
}

/// The step's screenshot name, when it is one pinned Node would serve.
fn step_image(step: &Map<String, Value>) -> Option<&str> {
    step.get("image")
        .and_then(Value::as_str)
        .filter(|image| !image.is_empty())
}

/// Pinned Node's `withImageUrl`.
fn with_image_url(
    thread_id: &str,
    thread: &File,
    mut step: Map<String, Value>,
) -> Map<String, Value> {
    let run = step["generation"].as_str().unwrap_or("").to_owned();
    match step_image(&step).map(str::to_owned) {
        Some(image) if image_name(&image) => {
            if image_file(thread, &run, &image).is_some() {
                step.insert(
                    "imageUrl".into(),
                    json!(format!("/api/threads/{thread_id}/evidence/{run}/{image}")),
                );
            } else {
                step.insert("imageUrl".into(), Value::Null);
                step.insert("imageGone".into(), json!("evicted"));
            }
        }
        _ => {
            step.insert("imageUrl".into(), Value::Null);
        }
    }
    step
}

fn list(
    thread_id: &str,
    thread: Option<&File>,
    run: Option<&str>,
    after: u64,
    limit: u64,
) -> Value {
    let steps: Vec<Map<String, Value>> = thread
        .map(|dir| read_steps(dir, run))
        .unwrap_or_default()
        .into_iter()
        .filter(|step| {
            step["step"]
                .as_f64()
                .is_some_and(|number| number > after as f64)
        })
        .collect();
    let more = steps.len() as u64 > limit;
    let page: Vec<Map<String, Value>> = steps.into_iter().take(limit as usize).collect();
    let next_after = if more {
        page.last().map_or(Value::Null, |step| step["step"].clone())
    } else {
        Value::Null
    };
    let page: Vec<Value> = page
        .into_iter()
        .map(|step| match thread {
            Some(dir) => Value::Object(with_image_url(thread_id, dir, step)),
            None => Value::Object(step),
        })
        .collect();
    json!({ "threadId": thread_id, "steps": page, "nextAfter": next_after })
}

fn octal(field: &mut [u8], value: u64) {
    let text = format!("{value:0width$o}", width = field.len() - 1);
    field[..text.len()].copy_from_slice(text.as_bytes());
}

/// A POSIX ustar header for a regular file of mode 0600; every name here is under 100 bytes.
fn tar_header(name: &str, size: u64, mtime: u64) -> io::Result<[u8; BLOCK]> {
    let bytes = name.as_bytes();
    if bytes.len() > 100 || size >= 1 << 33 {
        return Err(io::Error::other("tar entry out of range"));
    }
    let mut block = [0u8; BLOCK];
    block[..bytes.len()].copy_from_slice(bytes);
    octal(&mut block[100..108], 0o600);
    octal(&mut block[108..116], 0);
    octal(&mut block[116..124], 0);
    octal(&mut block[124..136], size);
    octal(&mut block[136..148], mtime.min(0o77_777_777_777));
    block[148..156].fill(b' ');
    block[156] = b'0';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Ok(block)
}

fn pad(out: &mut impl Write, size: u64) -> io::Result<()> {
    let rest = (size % BLOCK as u64) as usize;
    if rest > 0 {
        out.write_all(&[0u8; BLOCK][..BLOCK - rest])?;
    }
    Ok(())
}

/// The export pinned Node's `exportTar` writes: `index.json`, then each screenshot still kept, as `<turn>/<file>`.
fn write_tar(
    thread_id: &str,
    thread: Option<&File>,
    now_ms: u64,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut files: Vec<(String, String, String)> = Vec::new();
    let mut named = std::collections::HashSet::new();
    let steps: Vec<Value> = thread
        .map(|dir| read_steps(dir, None))
        .unwrap_or_default()
        .into_iter()
        .map(|step| {
            let dir = thread.expect("steps come from a folder");
            let mut step = with_image_url(thread_id, dir, step);
            step.shift_remove("imageUrl");
            let run = step["generation"].as_str().unwrap_or("").to_owned();
            let kept = step_image(&step)
                .map(str::to_owned)
                .filter(|image| image_file(dir, &run, image).is_some());
            let name = kept.map(|image| {
                let name = format!("{run}/{image}");
                if named.insert(name.clone()) {
                    files.push((name.clone(), run.clone(), image));
                }
                name
            });
            step.insert("image".into(), name.map_or(Value::Null, Value::String));
            Value::Object(step)
        })
        .collect();
    let index = json!({ "v": 1, "threadId": thread_id, "exportedAt": now_ms, "steps": steps });
    let mut text = Vec::new();
    let mut writer = serde_json::Serializer::with_formatter(
        &mut text,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    serde::Serialize::serialize(&index, &mut writer).map_err(io::Error::other)?;
    text.push(b'\n');
    out.write_all(&tar_header("index.json", text.len() as u64, now_ms / 1000)?)?;
    out.write_all(&text)?;
    pad(out, text.len() as u64)?;
    if let Some(dir) = thread {
        for (name, run, image) in files {
            let Some(mut file) = image_file(dir, &run, &image) else {
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let size = metadata.len();
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_secs());
            out.write_all(&tar_header(&name, size, mtime)?)?;
            let mut left = size;
            let mut chunk = vec![0u8; CHUNK];
            while left > 0 {
                let want = left.min(CHUNK as u64) as usize;
                let read = file.read(&mut chunk[..want])?;
                if read == 0 {
                    break;
                }
                out.write_all(&chunk[..read])?;
                left -= read as u64;
            }
            // A screenshot that shrank while it was read keeps the size its header gave.
            while left > 0 {
                let zeros = left.min(CHUNK as u64) as usize;
                out.write_all(&vec![0u8; zeros])?;
                left -= zeros as u64;
            }
            pad(out, size)?;
        }
    }
    out.write_all(&[0u8; 2 * BLOCK])
}

/// Bytes handed to the response as they are written; a closed download stops the writer.
struct Channel {
    sender: mpsc::Sender<io::Result<Vec<u8>>>,
    buffer: Vec<u8>,
}

impl Write for Channel {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= CHUNK {
            self.flush()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.buffer);
        self.sender
            .blocking_send(Ok(bytes))
            .map_err(|_| io::Error::other("The download was closed."))
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn tar_response(thread_id: String, thread: Option<File>) -> Response {
    let (sender, mut receiver) = mpsc::channel::<io::Result<Vec<u8>>>(4);
    tokio::task::spawn_blocking(move || {
        let mut out = Channel {
            sender: sender.clone(),
            buffer: Vec::new(),
        };
        let written =
            write_tar(&thread_id, thread.as_ref(), now_ms(), &mut out).and_then(|()| out.flush());
        if let Err(error) = written {
            // The download ends broken, as pinned Node destroys the response.
            let _ = sender.blocking_send(Err(error));
        }
    });
    let body = Body::from_stream(stream::poll_fn(move |context| receiver.poll_recv(context)));
    let mut response = (StatusCode::OK, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-tar"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn image_response(file: File) -> Response {
    let file = tokio::fs::File::from_std(file);
    let body = Body::from_stream(stream::try_unfold(file, |mut file| async move {
        let mut bytes = vec![0u8; CHUNK];
        let read = tokio::io::AsyncReadExt::read(&mut file, &mut bytes).await?;
        if read == 0 {
            return Ok::<_, io::Error>(None);
        }
        bytes.truncate(read);
        Ok(Some((bytes, file)))
    }));
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body,
    )
        .into_response()
}

async fn serve(
    State(routes): State<Evidence>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let path = uri.path();
    let Some(target) = target(path) else {
        return error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"));
    };
    let reading = method == Method::GET;
    let grant = match caller(
        &routes.desktop,
        &headers,
        companion.is_some(),
        reading,
        !reading,
    ) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let answer = answer_for(&routes, &grant, &method, path, uri.query(), target).await;
    grant.response(answer)
}

async fn answer_for(
    routes: &Evidence,
    grant: &ReadGrant,
    method: &Method,
    path: &str,
    query: Option<&str>,
    target: Target<'_>,
) -> Response {
    let unavailable = || {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Browser steps could not be read",
        )
    };
    let thread = match target {
        Target::List(thread) | Target::Tar(thread) | Target::Image(thread, _, _) => thread,
    };
    let lease = routes.lease.lock().await;
    if lease.ensure_current().is_err() {
        return unavailable();
    }
    let Ok(roster) = roster(&lease) else {
        return unavailable();
    };
    // A member reads only conversations shown to them, refused before any route answers, as pinned Node's host does.
    if grant.member() && grant.visibility(&roster).hides(thread) {
        return error(StatusCode::NOT_FOUND, "no such conversation");
    }
    if method != Method::GET {
        return error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"));
    }
    let known = owned(&roster, thread);
    let Ok(folder) = thread_dir(&lease, thread) else {
        return unavailable();
    };
    drop(lease);
    match target {
        Target::List(thread) => {
            if !known {
                return error(StatusCode::NOT_FOUND, "no such conversation");
            }
            let run = first(query, "generation");
            let after = count(first(query, "after").as_deref(), 0, 9_007_199_254_740_991);
            let limit = count(first(query, "limit").as_deref(), 1, 500);
            let (Ok(after), Ok(limit)) = (after, limit) else {
                return error(StatusCode::BAD_REQUEST, QUERY_ERROR);
            };
            if run.as_deref().is_some_and(|run| !generation(run)) {
                return error(StatusCode::BAD_REQUEST, QUERY_ERROR);
            }
            let body = list(
                thread,
                folder.as_ref(),
                run.as_deref(),
                after.unwrap_or(0),
                limit.unwrap_or(200),
            );
            (
                StatusCode::OK,
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                Json(body),
            )
                .into_response()
        }
        Target::Tar(thread) => {
            if !known {
                return error(StatusCode::NOT_FOUND, "no such conversation");
            }
            let mut response = tar_response(thread.to_owned(), folder);
            if let Ok(value) = HeaderValue::from_str(&format!(
                "attachment; filename=\"browser-steps-{thread}.tar\""
            )) {
                response
                    .headers_mut()
                    .insert(header::CONTENT_DISPOSITION, value);
            }
            response
        }
        Target::Image(_, run, step) => {
            match folder
                .filter(|_| known)
                .and_then(|dir| image_file(&dir, run, step))
            {
                Some(file) => image_response(file),
                None => error(StatusCode::NOT_FOUND, "no such screenshot"),
            }
        }
    }
}

#[cfg(test)]
mod tests;
