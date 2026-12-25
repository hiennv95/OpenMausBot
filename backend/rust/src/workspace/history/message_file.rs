use super::{Reads, known_thread};
use crate::workspace::ReadGrant;
use axum::body::Body;
use axum::extract::{Path as RoutePath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustix::fs::{Mode, OFlags, open};
use serde_json::{Value, json};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;

mod image_target;
mod media;
mod names;
mod reference;

const BODY_LIMIT: usize = 1_000_000;
const DOWNLOAD_MAX_BYTES: u64 = 500 * 1024 * 1024;
const SECRET_FOLDER: &str = ".openmausbot-secrets";
const SECRET_REFUSAL: &str = "That file holds a secret the person gave for your own commands only: it cannot be opened from chat, attached, published, uploaded or read by a helper.";

pub(super) struct Failure {
    status: StatusCode,
    message: String,
    code: Option<&'static str>,
    params: Option<Value>,
}

impl Failure {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).expect("status"),
            message: message.into(),
            code: None,
            params: None,
        }
    }

    fn coded(status: u16, message: impl Into<String>, code: &'static str) -> Self {
        Self {
            code: Some(code),
            ..Self::new(status, message)
        }
    }

    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(code) = self.code {
            body["code"] = code.into();
        }
        if let Some(params) = self.params {
            body["errorKey"] = "serverError.file.tooLarge".into();
            body["errorParams"] = params;
        }
        (self.status, axum::Json(body)).into_response()
    }
}

fn respond(status: u16, message: &str) -> Response {
    Failure::new(status, message).into_response()
}

fn outside() -> Failure {
    Failure::coded(
        403,
        "the linked file is outside this conversation's workspace",
        "outside_workspace",
    )
}

fn megabytes(bytes: u64, ceil: bool) -> String {
    let tenths = bytes as f64 / (1024.0 * 102.4);
    let tenths = if ceil { tenths.ceil() } else { tenths.round() };
    format!("{} MB", tenths / 10.0)
}

/// The words of a file over `limit` bytes, for the callers outside the route (`bot_files`).
pub(in crate::workspace) fn too_large_words(bytes: u64, limit: u64, path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "This file is {}, over the {} limit for opening files from chat. The file itself is still saved as {name}.",
        megabytes(bytes, true),
        megabytes(limit, false)
    )
}

/// `referencedPath(href)` of pinned Node: the local path a link names, or the status and words that refuse it.
pub(in crate::workspace) fn requested_path(
    href: &str,
    allow_unc: bool,
) -> Result<String, (u16, String)> {
    reference::path(href, false, allow_unc)
        .map_err(|failure| (failure.status.as_u16(), failure.message))
}

/// The name a person's own line gives a stored file it attaches, when its standalone tag names exactly `requested`.
pub(in crate::workspace) fn user_tag_name(text: &str, requested: &str) -> Option<String> {
    reference::attachment_name(text, requested)
}

pub(in crate::workspace) fn mime_of(path: &Path) -> &'static str {
    names::mime_for(path)
}

pub(in crate::workspace) fn in_secret_folder_path(path: &Path) -> bool {
    in_secret_folder(path)
}

pub(in crate::workspace) const SECRET_WORDS: &str = SECRET_REFUSAL;

fn too_large(bytes: u64, path: &Path) -> Failure {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let size = megabytes(bytes, true);
    let limit = megabytes(DOWNLOAD_MAX_BYTES, false);
    Failure {
        params: Some(json!({ "size": size, "limit": limit, "name": name })),
        ..Failure::coded(
            413,
            format!(
                "This file is {size}, over the {limit} limit for opening files from chat. The file itself is still saved as {name}."
            ),
            "file_too_large",
        )
    }
}

fn in_secret_folder(path: &Path) -> bool {
    path.to_string_lossy()
        .split(['/', '\\'])
        .any(|part| part == SECRET_FOLDER)
}

struct Opened {
    file: File,
    bytes: u64,
    name: String,
    mime: &'static str,
}

enum Attempt {
    Failed(Failure),
    Skipped,
}

impl From<Failure> for Attempt {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

fn canonical_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| {
            let canonical = std::fs::canonicalize(root).ok()?;
            canonical.is_dir().then_some(canonical)
        })
        .collect()
}

/// The handle is opened without following a final link and is compared with the path's canonical form afterwards,
/// as pinned Node does (server/message-file.ts `openCanonicalMessageFile`).
fn open_canonical(candidate: &Path, before: &Path, root: &Path) -> Result<Opened, Attempt> {
    if in_secret_folder(before) {
        return Err(Failure::new(403, SECRET_REFUSAL).into());
    }
    let handle = open(
        before,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Attempt::Skipped)?;
    let file = File::from(handle);
    let opened = file.metadata().map_err(|_| Attempt::Skipped)?;
    if opened.is_dir() {
        return Err(Failure::new(400, "the link points to a folder, not a file").into());
    }
    if !opened.is_file() {
        return Err(Failure::new(400, "the link does not point to a regular file").into());
    }
    if opened.len() > DOWNLOAD_MAX_BYTES {
        return Err(too_large(opened.len(), before).into());
    }
    let after = std::fs::canonicalize(candidate).map_err(|_| Attempt::Skipped)?;
    if !after.starts_with(root) {
        return Err(outside().into());
    }
    if in_secret_folder(&after) {
        return Err(Failure::new(403, SECRET_REFUSAL).into());
    }
    let path_now = std::fs::metadata(&after).map_err(|_| Attempt::Skipped)?;
    if opened.dev() != path_now.dev() || opened.ino() != path_now.ino() {
        return Err(Failure::new(409, "the linked file changed while it was being opened").into());
    }
    Ok(Opened {
        bytes: opened.len(),
        name: after
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        mime: names::mime_for(&after),
        file,
    })
}

fn open_message_file(href: &str, roots: &[PathBuf]) -> Result<Opened, Failure> {
    let requested = reference::path(href, false, true)?;
    let roots = canonical_roots(roots);
    if roots.is_empty() {
        return Err(Failure::new(404, "the linked file is unavailable"));
    }
    let requested = Path::new(&requested);
    let mut candidates: Vec<PathBuf> = if requested.is_absolute() {
        vec![reference::resolve(Path::new("/"), requested)]
    } else {
        roots
            .iter()
            .map(|root| reference::resolve(root, requested))
            .collect()
    };
    candidates.dedup();
    let mut saw_outside = false;
    for candidate in candidates {
        let Ok(before) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        let Some(root) = roots.iter().find(|root| before.starts_with(root)) else {
            saw_outside = true;
            continue;
        };
        match open_canonical(&candidate, &before, root) {
            Ok(opened) => return Ok(opened),
            Err(Attempt::Failed(failure)) => return Err(failure),
            Err(Attempt::Skipped) => {}
        }
    }
    Err(if saw_outside {
        outside()
    } else {
        Failure::new(404, "the linked file is unavailable")
    })
}

fn kept_original(href: &str, attachments: &Path, kept: &Path) -> Option<PathBuf> {
    let path = Path::new(href);
    let name = path.file_name()?.to_str()?;
    if !path.is_absolute()
        || reference::resolve(Path::new("/"), path.parent()?) != attachments
        || !names::kept_document(name)
    {
        return None;
    }
    let target = kept.join(name);
    target.exists().then_some(target)
}

fn disposition_and_type(
    opened: &Opened,
    display: Option<&str>,
    mode: &Serve,
) -> (String, &'static str) {
    let kind = match mode {
        Serve::Post => "attachment",
        Serve::Preview => return ("inline".to_owned(), opened.mime),
        Serve::Play(_) => "inline",
    };
    (
        names::disposition(&names::download_name(display, &opened.name), kind),
        opened.mime,
    )
}

pub(super) async fn post(
    State(reads): State<Reads>,
    RoutePath((thread, message_id)): RoutePath<(String, String)>,
    companion: Option<axum::Extension<crate::workspace::CompanionRead>>,
    request: Request,
) -> Response {
    let word = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    if !word(&thread) || !word(&message_id) {
        use crate::workspace::phone_history::{Needs, phone};
        match phone(&reads.app.desktop, request.headers(), Needs::Admin) {
            Err(refusal) => return *refusal,
            Ok(Some(_)) => {}
            Ok(None) => {
                if let Err(refusal) = reads
                    .app
                    .desktop
                    .authorize_fixture_mutation(request.headers())
                {
                    return crate::protocol::refusal_response(refusal);
                }
            }
        }
        return respond(404, &format!("no route: POST {}", request.uri().path()));
    }
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let grant = {
        if companion.is_none()
            && let Err(refusal) =
                crate::workspace::phone_history::mutation_peer(&reads.app.desktop, &headers)
        {
            return *refusal;
        }
        match crate::workspace::workspace_reader(&reads.app, &headers, companion) {
            Ok(grant) => grant,
            Err(refusal) => return *refusal,
        }
    };
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"))
    {
        return respond(415, "content-type must be application/json");
    }
    let visible = |reads: &Reads| {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        grant.visibility(&state.snapshot).thread(&thread)
    };
    if !known_thread(&reads, &thread) {
        return respond(404, "no such conversation");
    }
    let message = {
        let _held = reads.lease.lock().await;
        match reads.history.message(&thread, &message_id, None) {
            Ok(Some(message)) => message,
            Ok(None) => return respond(404, "no such message"),
            Err(_) => return respond(500, "couldn't read that conversation"),
        }
    };
    if !visible(&reads) {
        return respond(404, "no such conversation");
    }
    let attachments = message["attachments"]
        .as_array()
        .filter(|list| !list.is_empty());
    let text = message["text"].as_str().unwrap_or_default();
    let shares_only = message["kind"] != "text";
    let refusal = || respond(403, "that message does not share this file");
    if (shares_only && attachments.is_none()) || (text.is_empty() && attachments.is_none()) {
        return refusal();
    }
    let bytes = {
        use futures_util::StreamExt;
        let mut stream = body.into_data_stream();
        let mut kept = Vec::new();
        let mut size = 0usize;
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                return respond(400, "request body could not be read");
            };
            size += chunk.len();
            if size <= BODY_LIMIT {
                kept.extend_from_slice(&chunk);
            }
        }
        if size > BODY_LIMIT {
            return respond(413, "body too large");
        }
        kept
    };
    let request: Value = if bytes.is_empty() {
        json!({})
    } else {
        match omb_backend::json_input::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return respond(400, "invalid JSON body"),
        }
    };
    if !visible(&reads) {
        return respond(404, "no such conversation");
    }
    if request.is_null() {
        return respond(500, "Cannot read properties of null (reading 'path')");
    }
    let href = request["path"].as_str().unwrap_or_default().to_owned();
    answer(
        &reads,
        grant,
        &thread,
        &message,
        &request,
        href,
        Serve::Post,
    )
    .await
}

enum Serve {
    Post,
    Preview,
    Play(Option<String>),
}

static LINKS: media::Links = media::Links::new();

fn viewer_key(grant: &ReadGrant) -> String {
    #[cfg(unix)]
    if let ReadGrant::Session(session) = grant {
        return format!("session:{}", session.id());
    }
    "loopback".to_owned()
}

async fn answer(
    reads: &Reads,
    grant: ReadGrant,
    thread: &str,
    message: &Value,
    request: &Value,
    href: String,
    mode: Serve,
) -> Response {
    let visible = |reads: &Reads| {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        grant.visibility(&state.snapshot).thread(thread)
    };
    let attachments = message["attachments"]
        .as_array()
        .filter(|list| !list.is_empty());
    let text = message["text"].as_str().unwrap_or_default();
    let shares_only = message["kind"] != "text";
    let refusal = || respond(403, "that message does not share this file");
    if href.is_empty() {
        return respond(400, "path is required");
    }
    let requested_href = href.clone();
    let shared = (message["role"] == "bot")
        .then(|| {
            attachments.and_then(|list| list.iter().find(|item| item["path"] == href.as_str()))
        })
        .flatten();
    if shares_only && shared.is_none() {
        return refusal();
    }
    let display = if message["role"] == "user" {
        match reference::attachment_name(text, &href) {
            Some(name) => Some(name),
            None => return refusal(),
        }
    } else if let Some(item) = shared {
        (item["kind"] == "file")
            .then(|| item["name"].as_str().map(str::to_owned))
            .flatten()
    } else if !reference::can_link(text, &href) {
        return respond(403, "that bot message does not link to this file");
    } else {
        return respond(
            501,
            "files a bot links from its workspace are not served by this backend",
        );
    };
    if let Some(entry) = request.get("entry")
        && names::folder_entry(entry).is_none()
    {
        return respond(400, "entry must be one file name");
    }
    if request.get("entry").is_some() {
        return respond(501, "folder entries are not served by this backend");
    }
    let asks_link = request["media"] == true;
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let held = reads.lease.clone().lock_owned().await;
    if !visible(reads) {
        return respond(404, "no such conversation");
    }
    let data = held.directory().to_path_buf();
    let attachments_dir = data.join("attachments");
    let list_folder = request["listFolder"] == true;
    let owner_role = message["role"] == "user";
    let opened = tokio::task::spawn_blocking(move || {
        let _held = held;
        let kept = owner_role
            .then(|| kept_original(&href, &attachments_dir, &data.join("attachment-originals")))
            .flatten();
        match kept {
            Some(kept) => open_message_file(
                &kept.to_string_lossy(),
                &[data.join("attachment-originals")],
            )
            .map(|opened| (opened, true)),
            None => open_message_file(&href, &[attachments_dir]).map(|opened| (opened, false)),
        }
    })
    .await;
    let (opened, kept) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(failure)) => {
            if failure.status == StatusCode::BAD_REQUEST
                && failure.message.starts_with("the link points to a folder")
                && list_folder
            {
                return respond(501, "folder listings are not served by this backend");
            }
            return grant.response(failure.into_response());
        }
        Err(_) => return respond(500, "couldn't read that conversation"),
    };
    if (matches!(mode, Serve::Preview) || shared.is_some_and(|item| item["kind"] == "image"))
        && !opened.mime.starts_with("image/")
    {
        return grant.response(respond(415, "only images can be previewed here"));
    }
    if (asks_link || matches!(mode, Serve::Play(_))) && !media::streamable(opened.mime) {
        return grant.response(respond(415, "only videos and audio can be played here"));
    }
    if asks_link {
        let Some(id) = LINKS.issue(
            thread,
            message["id"].as_str().unwrap_or_default(),
            &requested_href,
            &viewer_key(&grant),
            std::time::Instant::now(),
        ) else {
            return respond(500, "couldn't make a link");
        };
        let mut response = (
            StatusCode::OK,
            axum::Json(json!({
                "url": format!(
                    "/api/threads/{thread}/messages/{}/file?media={id}",
                    message["id"].as_str().unwrap_or_default(),
                ),
                "mime": opened.mime,
                "bytes": opened.bytes,
            })),
        )
            .into_response();
        let headers = response.headers_mut();
        headers.insert("x-openmausbot-media", HeaderValue::from_static("1"));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        return grant.response(response);
    }
    let playing = matches!(mode, Serve::Play(_));
    let inline = playing || matches!(mode, Serve::Preview);
    let (disposition, mime) = disposition_and_type(&opened, display.as_deref(), &mode);
    let range = match &mode {
        Serve::Play(raw) => media::capped(media::parse_range(raw.as_deref(), opened.bytes)),
        _ => media::Range::None,
    };
    if range == media::Range::Unsatisfiable {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes */{}", opened.bytes)).expect("header"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        return grant.response(response);
    }
    let (start, end) = match range {
        media::Range::Bytes(start, end) => (start, end as i128),
        _ => (0, opened.bytes as i128 - 1),
    };
    let length = (end - start as i128 + 1) as u64;
    let mut response = Response::new(Body::empty());
    if matches!(range, media::Range::Bytes(..)) {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-type", mime),
        ("cache-control", "private, no-store"),
        ("cdn-cache-control", "no-store"),
        ("cloudflare-cdn-cache-control", "no-store"),
        ("pragma", "no-cache"),
        ("vary", "Authorization"),
        ("x-content-type-options", "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    if inline {
        headers.insert(
            "cross-origin-resource-policy",
            HeaderValue::from_static("same-origin"),
        );
        headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    }
    if playing {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if kept {
        headers.insert("x-openmausbot-kept-original", HeaderValue::from_static("1"));
    }
    if matches!(range, media::Range::Bytes(..)) {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{}", opened.bytes))
                .expect("header"),
        );
    }
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if length > 0 {
        use tokio::io::AsyncSeekExt;
        let mut file = tokio::fs::File::from_std(opened.file);
        if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return respond(500, "couldn't read that file");
        }
        *response.body_mut() = Body::from_stream(futures_util::stream::unfold(
            (file, length, permit),
            |(mut file, mut left, permit)| async move {
                if left == 0 {
                    return None;
                }
                let mut chunk = vec![0; left.min(64 * 1024) as usize];
                match file.read(&mut chunk).await {
                    Ok(0) | Err(_) => None,
                    Ok(read) => {
                        chunk.truncate(read);
                        left -= read as u64;
                        Some((Ok::<_, std::io::Error>(chunk), (file, left, permit)))
                    }
                }
            },
        ));
    }
    grant.response(response)
}

pub(super) async fn get(
    State(reads): State<Reads>,
    RoutePath((thread, message_id)): RoutePath<(String, String)>,
    companion: Option<axum::Extension<crate::workspace::CompanionRead>>,
    request: Request,
) -> Response {
    let word = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    let grant = match crate::workspace::workspace_grant(
        &reads.app.desktop,
        request.headers(),
        !word(&thread) || !word(&message_id),
        companion,
    ) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let params: Vec<(String, String)> =
        url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let first = |key: &str| {
        params
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let preview = first("preview") == Some("1");
    let link = if preview {
        None
    } else {
        first("media").filter(|id| !id.is_empty())
    };
    if !(preview || link.is_some()) || !word(&thread) || !word(&message_id) {
        return grant.response(respond(
            404,
            &format!("no route: GET {}", request.uri().path()),
        ));
    }
    let visible = |reads: &Reads| {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        grant.visibility(&state.snapshot).thread(&thread)
    };
    if !known_thread(&reads, &thread) {
        return grant.response(respond(404, "no such conversation"));
    }
    let message = {
        let _held = reads.lease.lock().await;
        match reads.history.message(&thread, &message_id, None) {
            Ok(Some(message)) => message,
            Ok(None) => return grant.response(respond(404, "no such message")),
            Err(_) => return grant.response(respond(500, "couldn't read that conversation")),
        }
    };
    if !visible(&reads) {
        return grant.response(respond(404, "no such conversation"));
    }
    let attachments = message["attachments"]
        .as_array()
        .filter(|list| !list.is_empty());
    let text = message["text"].as_str().unwrap_or_default();
    if (message["kind"] != "text" && attachments.is_none())
        || (text.is_empty() && attachments.is_none())
    {
        return grant.response(respond(403, "that message does not share this file"));
    }
    let id = message["id"].as_str().unwrap_or_default();
    let href = if let Some(link) = link {
        let Some(path) = LINKS.path_of(
            link,
            &thread,
            id,
            &viewer_key(&grant),
            std::time::Instant::now(),
        ) else {
            return grant.response(
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({
                        "error": "that video link has expired",
                        "code": "media_link_expired",
                    })),
                )
                    .into_response(),
            );
        };
        path
    } else {
        let Some(offset) = first("ref")
            .filter(|raw| !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
        else {
            return grant.response(respond(400, "ref must identify a rendered image"));
        };
        match offset
            .parse::<u64>()
            .ok()
            .filter(|offset| *offset < 1 << 53)
        {
            None => String::new(),
            Some(offset) => match image_target::image_target(text, offset) {
                Ok(target) => target.unwrap_or_default(),
                Err(image_target::Unsure) => {
                    return grant.response(respond(
                        501,
                        "images with this Markdown are not previewed by this backend",
                    ));
                }
            },
        }
    };
    let mode = if preview {
        Serve::Preview
    } else {
        Serve::Play(
            request
                .headers()
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
        )
    };
    answer(&reads, grant, &thread, &message, &json!({}), href, mode).await
}
