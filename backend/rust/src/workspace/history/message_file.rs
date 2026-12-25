use super::{Reads, known_thread};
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

mod folder;
mod image_target;
mod media;
mod names;
mod reference;

static MEDIA_LINKS: std::sync::LazyLock<media::MediaLinks> =
    std::sync::LazyLock::new(Default::default);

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
    /// What the person first sent, kept beside the copy the bot was given.
    original: bool,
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
        original: false,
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

fn disposition_and_type(opened: &Opened, display: Option<&str>) -> (String, &'static str) {
    (
        names::disposition(&names::download_name(display, &opened.name)),
        opened.mime,
    )
}

enum Opening {
    File(Opened),
    Listed(folder::Folder),
}

fn held_directory(held: &omb_backend::workspace_lease::WorkspaceLease) -> PathBuf {
    held.directory().to_path_buf()
}

impl Failure {
    fn directory(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST
            && self.message.starts_with("the link points to a folder")
    }
}

/// A file a person's line or a bot's attachment shares, from the attachments folder: what the person first sent when it
/// is kept, or one listed entry of a shared folder.
fn open_shared(
    data: PathBuf,
    href: &str,
    entry: Option<&str>,
    owner_role: bool,
) -> Result<Opened, Failure> {
    let attachments = data.join("attachments");
    if let Some(entry) = entry {
        let folder = folder::read(href, std::slice::from_ref(&attachments))?;
        if !folder.lists(entry) {
            return Err(Failure::new(404, "the linked file is unavailable"));
        }
        let link = folder::file_link(&folder.path.join(entry))
            .ok_or_else(|| Failure::new(404, "the linked file is unavailable"))?;
        return open_message_file(&link, &[attachments]);
    }
    let originals = data.join("attachment-originals");
    match owner_role
        .then(|| kept_original(href, &attachments, &originals))
        .flatten()
    {
        Some(kept) => {
            open_message_file(&kept.to_string_lossy(), &[originals]).map(|opened| Opened {
                original: true,
                ..opened
            })
        }
        None => open_message_file(href, &[attachments]),
    }
}

/// Node's `mediaViewerKey`: the session that asked for a link, or the owner on this computer.
fn viewer(grant: &crate::workspace::read_grant::ReadGrant) -> String {
    grant
        .session_id()
        .map_or_else(|| "loopback".to_owned(), |id| format!("session:{id}"))
}

fn stream<P: Send + 'static>(file: File, start: u64, length: u64, permit: P) -> Body {
    use std::io::{Seek, SeekFrom};
    let mut file = file;
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return Body::empty();
    }
    let file = tokio::fs::File::from_std(file);
    Body::from_stream(futures_util::stream::unfold(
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
    ))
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
    if href.is_empty() {
        return respond(400, "path is required");
    }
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
    let entry = match request.get("entry") {
        None => None,
        Some(entry) => match names::folder_entry(entry) {
            Some(entry) => Some(entry.to_owned()),
            None => return respond(400, "entry must be one file name"),
        },
    };
    let asks_media = request["media"] == true;
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let held = reads.lease.clone().lock_owned().await;
    if !visible(&reads) {
        return respond(404, "no such conversation");
    }
    let list_folder = request["listFolder"] == true && entry.is_none();
    let owner_role = message["role"] == "user";
    let wanted = href.clone();
    let wanted_entry = entry.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let _held = held;
        let opened = open_shared(
            held_directory(&_held),
            &wanted,
            wanted_entry.as_deref(),
            owner_role,
        );
        match opened {
            Err(failure) if list_folder && failure.directory() => {
                folder::read(&wanted, &[held_directory(&_held).join("attachments")])
                    .map(Opening::Listed)
            }
            other => other.map(Opening::File),
        }
    })
    .await;
    let opened = match opened {
        Ok(Ok(Opening::File(opened))) => opened,
        Ok(Ok(Opening::Listed(folder))) => {
            let mut response = axum::Json(folder.listing).into_response();
            let headers = response.headers_mut();
            headers.insert("x-openmausbot-folder", HeaderValue::from_static("1"));
            headers.insert(
                "cache-control",
                HeaderValue::from_static("private, no-store"),
            );
            return grant.response(response);
        }
        Ok(Err(failure)) => return grant.response(failure.into_response()),
        Err(_) => return respond(500, "couldn't read that conversation"),
    };
    if shared.is_some_and(|item| item["kind"] == "image") && !opened.mime.starts_with("image/") {
        return grant.response(respond(415, "only images can be previewed here"));
    }
    if asks_media {
        if !media::streamable(opened.mime) {
            return grant.response(respond(415, "only videos and audio can be played here"));
        }
        let link = media::Grant {
            thread: thread.clone(),
            message: message_id.clone(),
            path: href,
            entry,
        };
        let Some(id) = MEDIA_LINKS.issue(link, viewer(&grant)) else {
            return respond(500, "couldn't read that conversation");
        };
        let mut response = axum::Json(json!({
            "url": format!("/api/threads/{thread}/messages/{message_id}/file?media={id}"),
            "mime": opened.mime,
            "bytes": opened.bytes,
        }))
        .into_response();
        let headers = response.headers_mut();
        headers.insert("x-openmausbot-media", HeaderValue::from_static("1"));
        headers.insert(
            "cache-control",
            HeaderValue::from_static("private, no-store"),
        );
        return grant.response(response);
    }
    let (disposition, mime) = disposition_and_type(&opened, display.as_deref());
    let mut response = Response::new(Body::empty());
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
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(opened.bytes));
    if opened.original {
        headers.insert("x-openmausbot-kept-original", HeaderValue::from_static("1"));
    }
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if opened.bytes > 0 {
        *response.body_mut() = stream(opened.file, 0, opened.bytes, permit);
    }
    grant.response(response)
}

pub(super) async fn get(
    State(reads): State<Reads>,
    RoutePath((thread, message_id)): RoutePath<(String, String)>,
    companion: Option<axum::Extension<crate::workspace::CompanionRead>>,
    request: Request,
) -> Response {
    let grant = match crate::workspace::workspace_reader(&reads.app, request.headers(), companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let query = request.uri().query().unwrap_or_default();
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let value = |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let word = |value: &str| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    let no_route = || respond(404, &format!("no route: GET {}", request.uri().path()));
    if !word(&thread) || !word(&message_id) {
        return grant.response(no_route());
    }
    if value("preview") == Some("1") {
        let shown = Shown::Picture(value("ref"));
        return grant.response(show(&reads, &grant, &thread, &message_id, shown).await);
    }
    let Some(id) = value("media")
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
    else {
        return grant.response(no_route());
    };
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let shown = Shown::Media(&id, range.as_deref());
    grant.response(show(&reads, &grant, &thread, &message_id, shown).await)
}

enum Shown<'a> {
    /// `?media=`: a link a POST handed out, and the range the player asks for.
    Media(&'a str, Option<&'a str>),
    /// `?preview=1&ref=`: the picture rendered at that UTF-16 offset of the message.
    Picture(Option<&'a str>),
}

fn picture_at(text: &str, offset: Option<&str>) -> Result<String, Box<Response>> {
    let Some(offset) =
        offset.filter(|raw| !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
    else {
        return Err(Box::new(respond(400, "ref must identify a rendered image")));
    };
    let target = match offset.parse::<u64>().ok().filter(|at| *at < 1 << 53) {
        None => None,
        Some(at) => image_target::image_target(text, at).map_err(|_| {
            Box::new(respond(
                501,
                "images with this Markdown are not previewed by this backend",
            ))
        })?,
    };
    target.ok_or_else(|| Box::new(respond(400, "path is required")))
}

/// What a message shows inline by GET, with every check of the POST run again.
async fn show(
    reads: &Reads,
    grant: &crate::workspace::read_grant::ReadGrant,
    thread: &str,
    message_id: &str,
    shown: Shown<'_>,
) -> Response {
    let visible = |reads: &Reads| {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        grant.visibility(&state.snapshot).thread(thread)
    };
    if !known_thread(reads, thread) {
        return respond(404, "no such conversation");
    }
    let message = {
        let _held = reads.lease.lock().await;
        match reads.history.message(thread, message_id, None) {
            Ok(Some(message)) => message,
            Ok(None) => return respond(404, "no such message"),
            Err(_) => return respond(500, "couldn't read that conversation"),
        }
    };
    if !visible(reads) {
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
    let picture = matches!(shown, Shown::Picture(_));
    let (href, entry, range) = match shown {
        Shown::Media(id, range) => {
            let Some(link) = MEDIA_LINKS.redeem(id, thread, message_id, &viewer(grant)) else {
                return Failure::coded(404, "that video link has expired", "media_link_expired")
                    .into_response();
            };
            (link.path, link.entry, range)
        }
        Shown::Picture(offset) => match picture_at(text, offset) {
            Ok(href) => (href, None, None),
            Err(refusal) => return *refusal,
        },
    };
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
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let held = reads.lease.clone().lock_owned().await;
    if !visible(reads) {
        return respond(404, "no such conversation");
    }
    let owner_role = message["role"] == "user";
    let opened = tokio::task::spawn_blocking(move || {
        let data = held_directory(&held);
        let opened = open_shared(data, &href, entry.as_deref(), owner_role);
        drop(held);
        opened
    })
    .await;
    let opened = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(failure)) => return failure.into_response(),
        Err(_) => return respond(500, "couldn't read that conversation"),
    };
    if (picture || shared.is_some_and(|item| item["kind"] == "image"))
        && !opened.mime.starts_with("image/")
    {
        return respond(415, "only images can be previewed here");
    }
    if !picture && !media::streamable(opened.mime) {
        return respond(415, "only videos and audio can be played here");
    }
    let (start, end, partial) = match media::range(range, opened.bytes) {
        media::Range::Unsatisfiable => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            let headers = response.headers_mut();
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{}", opened.bytes)) {
                headers.insert(header::CONTENT_RANGE, value);
            }
            headers.insert(
                "cache-control",
                HeaderValue::from_static("private, no-store"),
            );
            headers.insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            return response;
        }
        media::Range::Bytes(start, end) => (start, end, true),
        media::Range::None => (0, opened.bytes.saturating_sub(1), false),
    };
    let length = if opened.bytes == 0 {
        0
    } else {
        end - start + 1
    };
    let name = names::download_name(display.as_deref(), &opened.name);
    let mut response = Response::new(Body::empty());
    if partial {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let headers = response.headers_mut();
    for (key, value) in [
        ("content-type", opened.mime),
        ("cache-control", "private, no-store"),
        ("cdn-cache-control", "no-store"),
        ("cloudflare-cdn-cache-control", "no-store"),
        ("pragma", "no-cache"),
        ("vary", "Authorization"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-resource-policy", "same-origin"),
        ("referrer-policy", "no-referrer"),
    ] {
        headers.insert(key, HeaderValue::from_static(value));
    }
    if !picture {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if opened.original {
        headers.insert("x-openmausbot-kept-original", HeaderValue::from_static("1"));
    }
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if partial
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{}", opened.bytes))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    let disposition = if picture {
        "inline".to_owned()
    } else {
        names::disposition_as(&name, "inline")
    };
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if length > 0 {
        *response.body_mut() = stream(opened.file, start, length, permit);
    }
    response
}
