use super::{History, Reads, known_thread};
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
mod linked;
mod media;
mod names;
mod reference;

static MEDIA_LINKS: std::sync::LazyLock<media::MediaLinks> =
    std::sync::LazyLock::new(Default::default);

const BODY_LIMIT: usize = 1_000_000;
const DOWNLOAD_MAX_BYTES: u64 = 500 * 1024 * 1024;
const PREVIEW_MAX_BYTES: u64 = 25 * 1024 * 1024;
const SAFE_INTEGER: u64 = (1 << 53) - 1;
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

    fn directory(&self) -> bool {
        self.status == StatusCode::BAD_REQUEST
            && self.message.starts_with("the link points to a folder")
    }

    fn outside_workspace(&self) -> bool {
        self.code == Some("outside_workspace")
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

fn too_large(bytes: u64, limit: u64, path: &Path) -> Failure {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let size = megabytes(bytes, true);
    let limit = megabytes(limit, false);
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
fn open_canonical(
    candidate: &Path,
    before: &Path,
    max: u64,
    allowed_after: &dyn Fn(&Path) -> bool,
) -> Result<Opened, Attempt> {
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
    if opened.len() > max {
        return Err(too_large(opened.len(), max, before).into());
    }
    let after = std::fs::canonicalize(candidate).map_err(|_| Attempt::Skipped)?;
    if !allowed_after(&after) {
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

fn open_message_file(href: &str, roots: &[PathBuf], max: u64) -> Result<Opened, Failure> {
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
        match open_canonical(&candidate, &before, max, &|after| after.starts_with(root)) {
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

fn held_directory(held: &omb_backend::workspace_lease::WorkspaceLease) -> PathBuf {
    held.directory().to_path_buf()
}

/// Where a message's file may come from: the attachment store for what a person attached or a bot shared, the bot's
/// roots for a file its message links.
#[derive(Clone)]
enum Place {
    Shared { owner_role: bool },
    Linked(Vec<PathBuf>),
}

impl Place {
    fn roots(&self, data: &Path) -> Vec<PathBuf> {
        match self {
            Self::Shared { .. } => vec![data.join("attachments")],
            Self::Linked(roots) => roots.clone(),
        }
    }
}

struct Granted {
    display: Option<String>,
    place: Place,
    shared_image: bool,
}

/// The checks of pinned Node's route that decide whether `message` shares `href` at all, and from where.
async fn grant_place(
    reads: &Reads,
    thread: &str,
    message: &Value,
    href: &str,
) -> Result<Granted, Box<Response>> {
    let refusal = || respond(403, "that message does not share this file");
    let shares_only = message["kind"] != "text";
    let text = message["text"].as_str().unwrap_or_default().to_owned();
    let shared = (message["role"] == "bot")
        .then(|| {
            message["attachments"]
                .as_array()
                .and_then(|list| list.iter().find(|item| item["path"] == href))
        })
        .flatten();
    if shares_only && shared.is_none() {
        return Err(Box::new(refusal()));
    }
    let wanted = href.to_owned();
    if message["role"] == "user" {
        let name = tokio::task::spawn_blocking(move || reference::attachment_name(&text, &wanted))
            .await
            .ok()
            .flatten();
        return match name {
            Some(name) => Ok(Granted {
                display: Some(name),
                place: Place::Shared { owner_role: true },
                shared_image: false,
            }),
            None => Err(Box::new(refusal())),
        };
    }
    if let Some(item) = shared {
        return Ok(Granted {
            display: (item["kind"] == "file")
                .then(|| item["name"].as_str().map(str::to_owned))
                .flatten(),
            place: Place::Shared { owner_role: false },
            shared_image: item["kind"] == "image",
        });
    }
    let linked = tokio::task::spawn_blocking(move || reference::references_file(&text, &wanted))
        .await
        .unwrap_or(false);
    if !linked {
        return Err(Box::new(respond(
            403,
            "that bot message does not link to this file",
        )));
    }
    let data = held_directory(&*reads.lease.lock().await);
    let roots = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        linked::roots(&state.snapshot, &data, thread, message)
    };
    match roots {
        Ok(roots) => Ok(Granted {
            display: None,
            place: Place::Linked(roots),
            shared_image: false,
        }),
        Err(words) => Err(Box::new(respond(403, words))),
    }
}

/// A file a person's line or a bot's attachment shares, from the attachments folder: what the person first sent when it
/// is kept, or one listed entry of a shared folder. The flag says the bytes are the kept original.
fn open_place(
    data: &Path,
    href: &str,
    entry: Option<&str>,
    place: &Place,
    max: u64,
) -> Result<(Opened, bool), Failure> {
    let roots = place.roots(data);
    if let Some(entry) = entry {
        let folder = folder::read(href, &roots)?;
        if !folder.lists(entry) {
            return Err(Failure::new(404, "the linked file is unavailable"));
        }
        let link = folder::file_link(&folder.path.join(entry))
            .ok_or_else(|| Failure::new(404, "the linked file is unavailable"))?;
        return open_message_file(&link, &roots, max).map(|opened| (opened, false));
    }
    let attachments = data.join("attachments");
    let originals = data.join("attachment-originals");
    let kept = matches!(place, Place::Shared { owner_role: true })
        .then(|| kept_original(href, &attachments, &originals))
        .flatten();
    match kept {
        Some(kept) => open_message_file(&kept.to_string_lossy(), &[originals], max)
            .map(|opened| (opened, true)),
        None => open_message_file(href, &roots, max).map(|opened| (opened, false)),
    }
}

/// What the opening step ended with.
enum Opening {
    File {
        opened: Opened,
        display: Option<Option<String>>,
        kept: bool,
    },
    Listed(folder::Folder),
    CanOpenOutside(String),
}

struct OpenRequest {
    data: PathBuf,
    thread: String,
    message: Value,
    href: String,
    entry: Option<String>,
    place: Place,
    max: u64,
    list_folder: bool,
    owner_outside: Option<bool>,
}

/// Pinned Node's open and its fallbacks: the delivered copy of a linked file the bot also sent, the owner's explicit
/// open outside the workspace, and a listing for a client that asked for one.
fn open_requested(history: &History, request: OpenRequest) -> Result<Opening, Failure> {
    let OpenRequest {
        data,
        thread,
        message,
        href,
        entry,
        place,
        max,
        list_folder,
        owner_outside,
    } = request;
    let failure = match open_place(&data, &href, entry.as_deref(), &place, max) {
        Ok((opened, kept)) => {
            return Ok(Opening::File {
                opened,
                display: None,
                kept,
            });
        }
        Err(failure) => failure,
    };
    let plain_link = matches!(place, Place::Linked(_)) && entry.is_none();
    let name = (plain_link
        && (failure.outside_workspace() || failure.status == StatusCode::NOT_FOUND))
        .then(|| reference::file_name(&href))
        .flatten();
    if let Some(name) = name
        && let Ok(page) = history.full(&thread)
    {
        let id = message["id"].as_str().unwrap_or_default();
        let linked = if message.get("parentId").is_none() {
            page.messages
                .iter()
                .find(|row| row["id"] == id)
                .unwrap_or(&message)
        } else {
            &message
        };
        if let Some(copy) = linked::delivered_copy(&page.messages, linked, &name, &href) {
            let path = copy["path"].as_str().unwrap_or_default();
            let opened = open_message_file(path, &[data.join("attachments")], max)?;
            return Ok(Opening::File {
                opened,
                display: Some(copy["name"].as_str().map(str::to_owned)),
                kept: false,
            });
        }
    }
    if failure.outside_workspace()
        && let Some(allow) = owner_outside
    {
        let refused = linked::refused_roots(&data);
        if allow {
            let opened = linked::open_outside(&href, &refused, max)?;
            return Ok(Opening::File {
                opened,
                display: None,
                kept: false,
            });
        }
        if linked::can_open_outside(&href, &refused) {
            return Ok(Opening::CanOpenOutside(failure.message));
        }
        return Err(failure);
    }
    if list_folder && entry.is_none() && failure.directory() {
        return folder::read(&href, &place.roots(&data)).map(Opening::Listed);
    }
    Err(failure)
}

/// Node's `mediaViewerKey`: the session that asked for a link, or the owner on this computer.
fn viewer(grant: &crate::workspace::read_grant::ReadGrant) -> String {
    grant
        .session_id()
        .map_or_else(|| "loopback".to_owned(), |id| format!("session:{id}"))
}

/// `ownerOrAdmin`: the desktop owner or an admin session. A Companion read is not counted, so it gets the plain refusal.
fn owner_or_admin(grant: &crate::workspace::read_grant::ReadGrant) -> bool {
    use crate::workspace::read_grant::ReadGrant;
    match grant {
        ReadGrant::Owner => true,
        ReadGrant::Companion => false,
        ReadGrant::Session(session) => matches!(
            session.viewer(),
            crate::standalone_sessions::SessionViewer::Admin
        ),
    }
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

fn kept_header(response: &mut Response, kept: bool) {
    if kept {
        response
            .headers_mut()
            .insert("x-openmausbot-kept-original", HeaderValue::from_static("1"));
    }
}

fn no_store_headers(response: &mut Response, mime: &'static str, inline: bool) {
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
}

fn word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(super) async fn post(
    State(reads): State<Reads>,
    RoutePath((thread, message_id)): RoutePath<(String, String)>,
    companion: Option<axum::Extension<crate::workspace::CompanionRead>>,
    request: Request,
) -> Response {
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
    if (shares_only && attachments.is_none()) || (text.is_empty() && attachments.is_none()) {
        return respond(403, "that message does not share this file");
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
    let granted = match grant_place(&reads, &thread, &message, &href).await {
        Ok(granted) => granted,
        Err(refusal) => return *refusal,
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
    let owner_outside = (owner_or_admin(&grant)
        && matches!(granted.place, Place::Linked(_))
        && entry.is_none()
        && !asks_media)
        .then(|| request["allowOutsideWorkspace"] == true && request["listFolder"] != true);
    let open_request = OpenRequest {
        data: held_directory(&held),
        thread: thread.clone(),
        message,
        href: href.clone(),
        entry: entry.clone(),
        place: granted.place.clone(),
        max: DOWNLOAD_MAX_BYTES,
        list_folder: request["listFolder"] == true,
        owner_outside,
    };
    let history = reads.history.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let _held = held;
        open_requested(&history, open_request)
    })
    .await;
    let (opened, display, kept) = match opened {
        Ok(Ok(Opening::File {
            opened,
            display,
            kept,
        })) => (opened, display.unwrap_or(granted.display), kept),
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
        Ok(Ok(Opening::CanOpenOutside(words))) => {
            let body =
                json!({ "error": words, "code": "outside_workspace", "canOpenOutside": true });
            return grant.response((StatusCode::FORBIDDEN, axum::Json(body)).into_response());
        }
        Ok(Err(failure)) => return grant.response(failure.into_response()),
        Err(_) => return respond(500, "couldn't read that conversation"),
    };
    if granted.shared_image && !opened.mime.starts_with("image/") {
        let mut response = respond(415, "only images can be previewed here");
        kept_header(&mut response, kept);
        return grant.response(response);
    }
    if asks_media {
        if !media::streamable(opened.mime) {
            let mut response = respond(415, "only videos and audio can be played here");
            kept_header(&mut response, kept);
            return grant.response(response);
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
        kept_header(&mut response, kept);
        return grant.response(response);
    }
    let disposition = names::disposition(&names::download_name(display.as_deref(), &opened.name));
    let mut response = Response::new(Body::empty());
    no_store_headers(&mut response, opened.mime, false);
    kept_header(&mut response, kept);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(opened.bytes));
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
    let no_route = || respond(404, &format!("no route: GET {}", request.uri().path()));
    if !word(&thread) || !word(&message_id) {
        return grant.response(no_route());
    }
    if value("preview") == Some("1") {
        let reference = value("ref").map(str::to_owned);
        return grant.response(preview(&reads, &grant, &thread, &message_id, reference).await);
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
    grant.response(play(&reads, &grant, &thread, &message_id, &id, range.as_deref()).await)
}

/// The stored message and the checks every GET runs before reading anything else.
async fn readable_message(
    reads: &Reads,
    grant: &crate::workspace::read_grant::ReadGrant,
    thread: &str,
    message_id: &str,
) -> Result<Value, Box<Response>> {
    if !known_thread(reads, thread) {
        return Err(Box::new(respond(404, "no such conversation")));
    }
    let message = {
        let _held = reads.lease.lock().await;
        match reads.history.message(thread, message_id, None) {
            Ok(Some(message)) => message,
            Ok(None) => return Err(Box::new(respond(404, "no such message"))),
            Err(_) => return Err(Box::new(respond(500, "couldn't read that conversation"))),
        }
    };
    let visible = {
        let state = reads.app.workspace.state.lock().expect("workspace lock");
        grant.visibility(&state.snapshot).thread(thread)
    };
    if !visible {
        return Err(Box::new(respond(404, "no such conversation")));
    }
    let attachments = message["attachments"]
        .as_array()
        .is_some_and(|list| !list.is_empty());
    let text = message["text"].as_str().unwrap_or_default();
    if (message["kind"] != "text" && !attachments) || (text.is_empty() && !attachments) {
        return Err(Box::new(respond(
            403,
            "that message does not share this file",
        )));
    }
    Ok(message)
}

/// Opens the file of a GET after the place was granted, with the delivered copy as Node's fallback.
async fn open_for_get(
    reads: &Reads,
    thread: &str,
    message: Value,
    href: String,
    entry: Option<String>,
    place: Place,
    max: u64,
) -> Result<
    (
        Opened,
        Option<Option<String>>,
        bool,
        tokio::sync::OwnedSemaphorePermit,
    ),
    Box<Response>,
> {
    let Some(permit) = reads.asset_slots.acquire().await else {
        return Err(Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()));
    };
    let held = reads.lease.clone().lock_owned().await;
    let request = OpenRequest {
        data: held_directory(&held),
        thread: thread.to_owned(),
        message,
        href,
        entry,
        place,
        max,
        list_folder: false,
        owner_outside: None,
    };
    let history = reads.history.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let _held = held;
        open_requested(&history, request)
    })
    .await;
    match opened {
        Ok(Ok(Opening::File {
            opened,
            display,
            kept,
        })) => Ok((opened, display, kept, permit)),
        Ok(Ok(_)) | Err(_) => Err(Box::new(respond(500, "couldn't read that conversation"))),
        Ok(Err(failure)) => Err(Box::new(failure.into_response())),
    }
}

/// `GET ?preview=1&ref=`: the image a message renders at that source offset, inline.
async fn preview(
    reads: &Reads,
    grant: &crate::workspace::read_grant::ReadGrant,
    thread: &str,
    message_id: &str,
    reference: Option<String>,
) -> Response {
    let message = match readable_message(reads, grant, thread, message_id).await {
        Ok(message) => message,
        Err(refusal) => return *refusal,
    };
    let Some(offset) = reference
        .filter(|raw| !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()))
        .map(|raw| raw.parse::<u64>().unwrap_or(u64::MAX))
    else {
        return respond(400, "ref must identify a rendered image");
    };
    let text = message["text"].as_str().unwrap_or_default().to_owned();
    let href = if offset > SAFE_INTEGER {
        None
    } else {
        tokio::task::spawn_blocking(move || {
            omb_backend::markdown_links::image_target_at(&text, offset)
        })
        .await
        .ok()
        .flatten()
    };
    let Some(href) = href.filter(|href| !href.is_empty()) else {
        return respond(400, "path is required");
    };
    let granted = match grant_place(reads, thread, &message, &href).await {
        Ok(granted) => granted,
        Err(refusal) => return *refusal,
    };
    let (opened, _, kept, permit) = match open_for_get(
        reads,
        thread,
        message,
        href,
        None,
        granted.place,
        PREVIEW_MAX_BYTES,
    )
    .await
    {
        Ok(opened) => opened,
        Err(refusal) => return *refusal,
    };
    let mut response = if opened.mime.starts_with("image/") {
        let mut response = Response::new(Body::empty());
        no_store_headers(&mut response, opened.mime, true);
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(opened.bytes));
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        );
        if opened.bytes > 0 {
            *response.body_mut() = stream(opened.file, 0, opened.bytes, permit);
        }
        response
    } else {
        respond(415, "only images can be previewed here")
    };
    kept_header(&mut response, kept);
    response
}

/// The GET a player makes with the link a POST handed out (`?media=`), answered inline and in ranges.
async fn play(
    reads: &Reads,
    grant: &crate::workspace::read_grant::ReadGrant,
    thread: &str,
    message_id: &str,
    id: &str,
    range: Option<&str>,
) -> Response {
    let message = match readable_message(reads, grant, thread, message_id).await {
        Ok(message) => message,
        Err(refusal) => return *refusal,
    };
    let Some(link) = MEDIA_LINKS.redeem(id, thread, message_id, &viewer(grant)) else {
        return Failure::coded(404, "that video link has expired", "media_link_expired")
            .into_response();
    };
    let href = link.path;
    let granted = match grant_place(reads, thread, &message, &href).await {
        Ok(granted) => granted,
        Err(refusal) => return *refusal,
    };
    let (opened, display, kept, permit) = match open_for_get(
        reads,
        thread,
        message,
        href,
        link.entry,
        granted.place,
        DOWNLOAD_MAX_BYTES,
    )
    .await
    {
        Ok(opened) => opened,
        Err(refusal) => return *refusal,
    };
    let display = display.unwrap_or(granted.display);
    let mut response = media_response(
        opened,
        display.as_deref(),
        granted.shared_image,
        range,
        permit,
    );
    kept_header(&mut response, kept);
    response
}

fn media_response(
    opened: Opened,
    display: Option<&str>,
    shared_image: bool,
    range: Option<&str>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    if shared_image && !opened.mime.starts_with("image/") {
        return respond(415, "only images can be previewed here");
    }
    if !media::streamable(opened.mime) {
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
    let name = names::download_name(display, &opened.name);
    let mut response = Response::new(Body::empty());
    if partial {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    no_store_headers(&mut response, opened.mime, true);
    let headers = response.headers_mut();
    headers.insert("accept-ranges", HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if partial
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{}", opened.bytes))
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&names::disposition_as(&name, "inline")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if length > 0 {
        *response.body_mut() = stream(opened.file, start, length, permit);
    }
    response
}
