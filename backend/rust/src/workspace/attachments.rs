use super::CompanionRead;
use super::history::History;
use super::phone_history::{Needs, phone};
use crate::desktop::{Desktop, FixturePeer};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
#[cfg(not(feature = "companion-direct"))]
use no_phones::{CompanionDevice, CompanionUpload, CompanionUploadGrant};
#[cfg(feature = "companion-direct")]
use omb_backend::companion::direct::origin::{
    CompanionDevice, CompanionUpload, CompanionUploadGrant,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, linkat, open, openat, statat, unlinkat};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use unicode_normalization::UnicodeNormalization;

/// A build without the phone listener has no value of these types, so no request can carry one.
#[cfg(not(feature = "companion-direct"))]
mod no_phones {
    pub(super) enum CompanionUpload {}
    pub(super) enum CompanionDevice {}
    #[derive(Clone)]
    pub(super) enum CompanionUploadGrant {}

    impl CompanionDevice {
        pub(super) fn id(&self) -> &str {
            match *self {}
        }
    }

    impl CompanionUploadGrant {
        pub(super) fn is_authorized(&self) -> bool {
            match *self {}
        }
    }
}

pub(in crate::workspace) const FILE_MAX_BYTES: u64 = 100 * 1024 * 1024;
pub(in crate::workspace) const IMAGE_MAX_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_ATTACHMENTS_MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_UPLOAD_OWNERS: usize = 5_000;
const MAX_UPLOADS: usize = 2;
const STREAM_CHUNK_BYTES: u64 = 64 * 1024;

fn error(status: StatusCode, message: String) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(in crate::workspace) type Rejection = (StatusCode, String);

fn reject(status: StatusCode, message: &str) -> Rejection {
    (status, message.to_owned())
}

fn refused((status, message): Rejection) -> Response {
    error(status, message)
}

fn bad_request(message: &str) -> Rejection {
    reject(StatusCode::BAD_REQUEST, message)
}

fn image_too_large() -> Rejection {
    reject(
        StatusCode::PAYLOAD_TOO_LARGE,
        &format!("image exceeds {IMAGE_MAX_BYTES} bytes"),
    )
}

fn file_too_large() -> Rejection {
    reject(
        StatusCode::PAYLOAD_TOO_LARGE,
        &format!("file exceeds {FILE_MAX_BYTES} bytes"),
    )
}

pub(in crate::workspace) fn image_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/gif" => Some(".gif"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

pub(in crate::workspace) fn file_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "video/mp4" => Some(".mp4"),
        "video/webm" => Some(".webm"),
        "video/quicktime" => Some(".mov"),
        "audio/opus" => Some(".opus"),
        "audio/ogg" => Some(".ogg"),
        "audio/mpeg" => Some(".mp3"),
        "audio/mp4" => Some(".m4a"),
        "audio/x-m4a" => Some(".m4a"),
        "audio/aac" => Some(".aac"),
        "audio/wav" => Some(".wav"),
        "audio/x-wav" => Some(".wav"),
        "audio/wave" => Some(".wav"),
        "audio/flac" => Some(".flac"),
        "audio/x-flac" => Some(".flac"),
        "audio/webm" => Some(".webm"),
        "text/plain" => Some(".txt"),
        "text/markdown" => Some(".md"),
        "text/csv" => Some(".csv"),
        "text/tab-separated-values" => Some(".tsv"),
        "application/json" => Some(".json"),
        "application/pdf" => Some(".pdf"),
        "application/rtf" => Some(".rtf"),
        "text/rtf" => Some(".rtf"),
        "application/msword" => Some(".doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some(".docx"),
        "application/vnd.ms-excel" => Some(".xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some(".xlsx"),
        "application/vnd.ms-powerpoint" => Some(".ppt"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Some(".pptx")
        }
        "application/vnd.oasis.opendocument.text" => Some(".odt"),
        "application/vnd.oasis.opendocument.spreadsheet" => Some(".ods"),
        "application/vnd.oasis.opendocument.presentation" => Some(".odp"),
        "application/zip" => Some(".zip"),
        "application/x-zip-compressed" => Some(".zip"),
        "application/vnd.rar" => Some(".rar"),
        "application/x-rar-compressed" => Some(".rar"),
        "application/x-7z-compressed" => Some(".7z"),
        "application/x-tar" => Some(".tar"),
        "application/gzip" => Some(".gz"),
        "application/x-gzip" => Some(".gz"),
        "application/x-compressed-tar" => Some(".tgz"),
        "application/x-bzip2" => Some(".bz2"),
        "application/x-xz" => Some(".xz"),
        _ => None,
    }
}

fn normalized_mime(raw: Option<&str>) -> String {
    raw.unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase()
}

fn valid_upload_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let ok = match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            14 => matches!(byte, b'1'..=b'8'),
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit(),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn upload_id(raw: Option<&str>) -> Result<Option<String>, Rejection> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let id = raw.trim().to_lowercase();
    if valid_upload_id(&id) {
        Ok(Some(id))
    } else {
        Err(bad_request("uploadId must be a UUID"))
    }
}

fn has_encoded_separator(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.windows(3).any(|window| {
        window[0] == b'%'
            && matches!(
                (
                    window[1].to_ascii_lowercase(),
                    window[2].to_ascii_lowercase()
                ),
                (b'0', b'0') | (b'2', b'f') | (b'5', b'c')
            )
    })
}

pub(in crate::workspace) fn sanitized_name(
    original: &str,
    mime: &str,
) -> Result<String, Rejection> {
    let normalized: String = original.nfkc().collect::<String>().trim().to_owned();
    if normalized.is_empty() {
        return Err(bad_request("name is required"));
    }
    if normalized.encode_utf16().count() > 512 {
        return Err(bad_request("name is too long"));
    }
    if normalized.contains(['/', '\\']) || has_encoded_separator(&normalized) {
        return Err(bad_request("name must be a filename, not a path"));
    }
    let dot = normalized.rfind('.');
    let own = match dot {
        Some(index) if index > 0 => normalized[index..].to_lowercase(),
        _ => String::new(),
    };
    let extension = match file_extension(mime) {
        Some(known) => known.to_owned(),
        None => {
            if own.len() >= 2
                && own.len() <= 11
                && own.as_bytes()[0] == b'.'
                && own[1..].bytes().all(|byte| byte.is_ascii_alphanumeric())
                && own.bytes().all(|byte| byte.is_ascii())
            {
                own
            } else {
                String::new()
            }
        }
    };
    let without_extension = match dot {
        Some(index) if index > 0 && !extension.is_empty() => &normalized[..index],
        _ => &normalized,
    };
    let safe: String = without_extension
        .chars()
        .map(|character| {
            let code = character as u32;
            if code <= 31
                || code == 127
                || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trailing = |character: char| character == '.' || character.is_whitespace();
    let stem = safe
        .trim_start_matches('.')
        .trim_end_matches(trailing)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let bounded: String = stem.chars().take(180).collect();
    if bounded.is_empty() {
        return Err(bad_request("name must contain visible characters"));
    }
    Ok(format!("{bounded}{extension}"))
}

fn declared_length(headers: &HeaderMap) -> Result<Option<u64>, Rejection> {
    let Some(raw) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
    else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(value) = trimmed.parse::<u64>()
    {
        return Ok(Some(value));
    }
    Err(bad_request("content-length must be a non-negative integer"))
}

pub(in crate::workspace) fn attachments_max_bytes() -> u64 {
    if let Ok(raw) = std::env::var("OMB_ATTACHMENTS_MAX_BYTES")
        && let Ok(value) = raw.trim().parse::<u64>()
        && value > 0
    {
        return value;
    }
    DEFAULT_ATTACHMENTS_MAX_BYTES
}

pub(in crate::workspace) fn store_full(max: u64) -> Rejection {
    let limit = if max >= 1024 * 1024 {
        format!("{} MB", max / (1024 * 1024))
    } else {
        format!("{max} bytes")
    };
    reject(
        StatusCode::INSUFFICIENT_STORAGE,
        &format!(
            "attachments storage is full ({limit} limit). Clear old attachments in Settings → Data → Storage (shown in Advanced mode; the switch is at the bottom of Settings)."
        ),
    )
}

pub(in crate::workspace) fn store_usage(dir: &File) -> u64 {
    let Ok(entries) = Dir::read_from(dir) else {
        return 0;
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| statat(dir, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW).ok())
        .filter(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
        .map(|stat| stat.st_size.max(0) as u64)
        .fold(0, u64::saturating_add)
}

fn served_mime(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        _ => None,
    }
}

fn valid_stored_stem(stem: &str) -> bool {
    !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn split_stored_name(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    let (stem, extension) = (&name[..dot], &name[dot + 1..]);
    if !valid_stored_stem(stem) || extension.contains('.') {
        return None;
    }
    Some((stem, extension))
}

enum AudioRange {
    None,
    Unsatisfiable,
    Range { start: u64, end: u64 },
}

fn parse_audio_range(header: Option<&str>, size: u64) -> AudioRange {
    let Some(raw) = header else {
        return AudioRange::None;
    };
    let raw = raw.trim();
    let Some(rest) = raw.strip_prefix("bytes=") else {
        return AudioRange::None;
    };
    let Some(dash) = rest.find('-') else {
        return AudioRange::None;
    };
    let (start_raw, end_raw) = (&rest[..dash], &rest[dash + 1..]);
    if !start_raw.bytes().all(|byte| byte.is_ascii_digit())
        || !end_raw.bytes().all(|byte| byte.is_ascii_digit())
        || end_raw.contains('-')
    {
        return AudioRange::None;
    }
    if start_raw.is_empty() {
        if end_raw.is_empty() {
            return AudioRange::None;
        }
        let suffix: u64 = end_raw.parse().unwrap_or(u64::MAX);
        if suffix == 0 || size == 0 {
            return AudioRange::Unsatisfiable;
        }
        return AudioRange::Range {
            start: size.saturating_sub(suffix),
            end: size - 1,
        };
    }
    let start: u64 = start_raw.parse().unwrap_or(u64::MAX);
    if start >= size {
        return AudioRange::Unsatisfiable;
    }
    if end_raw.is_empty() {
        return AudioRange::Range {
            start,
            end: size - 1,
        };
    }
    let end: u64 = end_raw.parse().unwrap_or(u64::MAX);
    if end < start {
        return AudioRange::None;
    }
    AudioRange::Range {
        start,
        end: end.min(size - 1),
    }
}

#[derive(Clone, PartialEq, Eq)]
enum UploadOwner {
    Desktop,
    Companion(String),
    Phone(String),
}

struct OwnerIndex {
    entries: HashMap<String, (UploadOwner, u64)>,
    next: u64,
}

impl OwnerIndex {
    fn note(&mut self, name: String, peer: UploadOwner) {
        self.next += 1;
        self.entries.insert(name, (peer, self.next));
        if self.entries.len() > MAX_UPLOAD_OWNERS
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, sequence))| *sequence)
                .map(|(name, _)| name.clone())
        {
            self.entries.remove(&oldest);
        }
    }

    fn owns(&self, name: &str, peer: &UploadOwner) -> bool {
        self.entries
            .get(name)
            .is_some_and(|(owner, _)| owner == peer)
    }
}

#[derive(Clone)]
struct Uploads {
    desktop: Arc<Desktop>,
    dir: PathBuf,
    history: Arc<History>,
    owners: Arc<Mutex<OwnerIndex>>,
    lease: Arc<tokio::sync::Mutex<WorkspaceLease>>,
    quota: Arc<tokio::sync::Mutex<()>>,
    slots: Arc<tokio::sync::Semaphore>,
    locks: Arc<tokio::sync::Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    data_dir: &Path,
    history: Arc<History>,
    lease: Arc<tokio::sync::Mutex<WorkspaceLease>>,
) -> Router {
    let state = Uploads {
        desktop,
        dir: data_dir.join("attachments"),
        history,
        lease,
        quota: Arc::new(tokio::sync::Mutex::new(())),
        slots: Arc::new(tokio::sync::Semaphore::new(MAX_UPLOADS)),
        owners: Arc::new(Mutex::new(OwnerIndex {
            entries: HashMap::new(),
            next: 0,
        })),
        locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
    };
    Router::new()
        .route("/api/attachments", post(upload_image))
        .route("/api/files", post(upload_file))
        .route("/api/attachments/{name}", get(download).delete(discard))
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

fn peer(request: &Request, uploads: &Uploads, needs: Needs) -> Result<UploadOwner, Box<Response>> {
    if request.extensions().get::<CompanionUpload>().is_some()
        || request.extensions().get::<CompanionRead>().is_some()
    {
        return request
            .extensions()
            .get::<CompanionDevice>()
            .map(|device| UploadOwner::Companion(device.id().to_owned()))
            .ok_or_else(|| Box::new(refused(not_found())));
    }
    if let Some(id) = phone(&uploads.desktop, request.headers(), needs)? {
        return Ok(UploadOwner::Phone(id));
    }
    match uploads
        .desktop
        .authorize_fixture_mutation(request.headers())
    {
        Ok(FixturePeer::Local) => Ok(UploadOwner::Desktop),
        Ok(FixturePeer::Companion) => Err(Box::new(refused(not_found()))),
        Err(refusal) => Err(Box::new(crate::protocol::refusal_response(refusal))),
    }
}

fn upload_slot(uploads: &Uploads) -> Result<tokio::sync::OwnedSemaphorePermit, Rejection> {
    uploads.slots.clone().try_acquire_owned().map_err(|_| {
        reject(
            StatusCode::SERVICE_UNAVAILABLE,
            "attachment upload in progress",
        )
    })
}

fn upload_owner(uploads: &Uploads, name: &str, owner: &UploadOwner) -> Result<(), Rejection> {
    let owners = uploads.owners.lock().expect("upload owner lock");
    if owners.entries.contains_key(name) && !owners.owns(name, owner) {
        return Err(not_found());
    }
    Ok(())
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if form_decode(name) == key {
            return Some(form_decode(value));
        }
    }
    None
}

fn form_decode(raw: &str) -> String {
    let spaces = raw.replace('+', " ");
    let bytes = spaces.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let pair = &spaces[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(pair, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn collect_image(body: Body) -> Result<Vec<u8>, Rejection> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| bad_request("upload failed"))?;
        if chunk.is_empty() {
            continue;
        }
        if bytes.len() as u64 + chunk.len() as u64 > IMAGE_MAX_BYTES {
            return Err(image_too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn lock_for(uploads: &Uploads, id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = uploads.locks.lock().await;
    if let Some(lock) = locks.get(id).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(id.to_owned(), Arc::downgrade(&lock));
    lock
}

pub(in crate::workspace) fn ensure_dir(dir: &Path) -> io::Result<File> {
    let parent = File::from(open(
        dir.parent().ok_or(io::ErrorKind::InvalidInput)?,
        super::folder::DIR,
        Mode::empty(),
    )?);
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    super::folder::ensure_private_dir(&parent, name)
}

pub(in crate::workspace) fn remove_upload(dir: &File, path: &Path) {
    if let Some(name) = path.file_name() {
        let _ = unlinkat(dir, name, AtFlags::empty());
    }
}

fn partial_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(
        ".openmaus-upload-{id}-{}.partial",
        uuid::Uuid::new_v4()
    ))
}

fn cleanup_partials_for_upload(dir: &File, upload_id: &str) {
    let prefix = format!(".openmaus-upload-{upload_id}-");
    let Ok(entries) = Dir::read_from(dir) else {
        return;
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        let name = entry.file_name().to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".partial") {
            let _ = unlinkat(dir, entry.file_name(), AtFlags::empty());
        }
    }
}

fn conflicting_extension(dir: &File, id: &str, extension: &str, known: &[&str]) -> bool {
    known.iter().any(|other| {
        *other != extension
            && statat(dir, format!("{id}{other}"), AtFlags::SYMLINK_NOFOLLOW).is_ok()
    })
}

pub(in crate::workspace) fn open_attachment(path: &Path) -> io::Result<std::fs::File> {
    let directory = open(
        path.parent().ok_or(io::ErrorKind::InvalidInput)?,
        super::folder::DIR,
        Mode::empty(),
    )?;
    let file = std::fs::File::from(openat(
        directory,
        path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

fn read_image(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_attachment(path)?;
    if file.metadata()?.len() > IMAGE_MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(IMAGE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > IMAGE_MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

pub(in crate::workspace) fn digest(path: &Path) -> io::Result<(u64, String)> {
    let file = open_attachment(path)?;
    if file.metadata()?.len() > FILE_MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut file = file.take(FILE_MAX_BYTES + 1);
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0; STREAM_CHUNK_BYTES as usize];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        if bytes > FILE_MAX_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        hash.update(&buffer[..read]);
    }
    Ok((bytes, format!("{:x}", hash.finalize())))
}

async fn upload_image(State(uploads): State<Uploads>, request: Request) -> Response {
    let peer = match peer(&request, &uploads, Needs::Client) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let _slot = match upload_slot(&uploads) {
        Ok(slot) => slot,
        Err(refusal) => return refused(refusal),
    };
    let grant = request.extensions().get::<CompanionUploadGrant>().cloned();
    let (parts, body) = request.into_parts();
    let query = parts.uri.query();
    let upload = match upload_id(query_value(query, "uploadId").as_deref()) {
        Ok(upload) => upload,
        Err(refusal) => return refused(refusal),
    };
    let mime = normalized_mime(
        parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
    );
    let Some(extension) = image_extension(&mime) else {
        return refused(bad_request("content-type must be an image type"));
    };
    match declared_length(&parts.headers) {
        Ok(None) => {}
        Ok(Some(declared)) if declared <= IMAGE_MAX_BYTES => {}
        Ok(Some(_)) => return refused(image_too_large()),
        Err(refusal) => return refused(refusal),
    }
    let bytes = match collect_image(body).await {
        Ok(bytes) => bytes,
        Err(refusal) => return refused(refusal),
    };
    if bytes.is_empty() {
        return refused(bad_request("empty image"));
    }
    let guard = match upload {
        Some(ref id) => Some(lock_for(&uploads, id).await.lock_owned().await),
        None => None,
    };
    let _guard = guard;
    if let Some(id) = &upload
        && let Err(refusal) = upload_owner(&uploads, &format!("{id}{extension}"), &peer)
    {
        return refused(refusal);
    }
    let quota = uploads.quota.clone().lock_owned().await;
    let dir = uploads.dir.clone();
    let name_hint = upload.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let _quota = quota;
        commit_image(
            &dir,
            name_hint.as_deref(),
            extension,
            &mime,
            &bytes,
            grant.as_ref(),
        )
    })
    .await
    .unwrap_or_else(|_| {
        Err(reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't save that image",
        ))
    });
    match saved {
        Ok(saved) => {
            uploads.owners.lock().expect("upload owner lock").note(
                Path::new(&saved.path)
                    .file_name()
                    .expect("stored upload filename")
                    .to_string_lossy()
                    .into_owned(),
                peer,
            );
            (
                StatusCode::CREATED,
                Json(json!({
                    "path": saved.path,
                    "mime": saved.mime,
                    "bytes": saved.bytes,
                })),
            )
                .into_response()
        }
        Err(refusal) => refused(refusal),
    }
}

struct SavedUpload {
    path: String,
    name: String,
    mime: String,
    bytes: u64,
}

const KNOWN_IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".gif", ".webp"];
const KNOWN_FILE_EXTENSIONS: &[&str] = &[
    ".mp4", ".webm", ".mov", ".opus", ".ogg", ".mp3", ".m4a", ".aac", ".wav", ".flac", ".txt",
    ".md", ".csv", ".tsv", ".json", ".pdf", ".rtf", ".doc", ".docx", ".xls", ".xlsx", ".ppt",
    ".pptx", ".odt", ".ods", ".odp", ".zip", ".rar", ".7z", ".tar", ".gz", ".tgz", ".bz2", ".xz",
    ".bin",
];

fn commit_image(
    dir: &Path,
    upload: Option<&str>,
    extension: &str,
    mime: &str,
    bytes: &[u8],
    grant: Option<&CompanionUploadGrant>,
) -> Result<SavedUpload, Rejection> {
    let directory = ensure_dir(dir).map_err(|_| {
        reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't save that image",
        )
    })?;
    if let Some(id) = upload {
        cleanup_partials_for_upload(&directory, id);
        let target = dir.join(format!("{id}{extension}"));
        if target.is_file() {
            let existing = read_image(&target).map_err(|_| not_regular())?;
            if existing != bytes {
                return Err(reject(
                    StatusCode::CONFLICT,
                    "uploadId was already used for different image bytes",
                ));
            }
            return stored_upload(&target, mime, bytes.len() as u64);
        }
        if conflicting_extension(&directory, id, extension, KNOWN_IMAGE_EXTENSIONS)
            || conflicting_extension(&directory, id, extension, KNOWN_FILE_EXTENSIONS)
        {
            return Err(reject(
                StatusCode::CONFLICT,
                "uploadId was already used for another content type",
            ));
        }
    }
    if store_usage(&directory).saturating_add(bytes.len() as u64) > attachments_max_bytes() {
        return Err(store_full(attachments_max_bytes()));
    }
    let id = upload
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let target = dir.join(format!("{id}{extension}"));
    let partial = partial_path(dir, &id);
    if write_new(&directory, &partial, bytes).is_err() {
        return Err(reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't save that image",
        ));
    }
    if grant.is_some_and(|grant| !grant.is_authorized()) {
        remove_upload(&directory, &partial);
        return Err(reject(
            StatusCode::UNAUTHORIZED,
            "paired device was revoked",
        ));
    }
    match linkat(
        &directory,
        partial.file_name().expect("upload filename"),
        &directory,
        target.file_name().expect("upload filename"),
        AtFlags::empty(),
    )
    .map_err(io::Error::from)
    {
        Ok(()) => {
            remove_upload(&directory, &partial);
        }
        Err(link) if link.kind() == io::ErrorKind::AlreadyExists => {
            let existing = read_image(&target);
            remove_upload(&directory, &partial);
            let existing = existing.map_err(|_| not_regular())?;
            if existing != bytes {
                return Err(reject(
                    StatusCode::CONFLICT,
                    "uploadId was already used for different image bytes",
                ));
            }
        }
        Err(_) => {
            remove_upload(&directory, &partial);
            return Err(reject(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't save that image",
            ));
        }
    }
    stored_upload(&target, mime, bytes.len() as u64)
}

/// A picture out of an imported package, stored as an upload; returns its file name.
pub(in crate::workspace) fn store_picture(
    dir: &Path,
    mime: &str,
    bytes: &[u8],
) -> Result<String, Rejection> {
    let extension = image_extension(mime)
        .ok_or_else(|| reject(StatusCode::BAD_REQUEST, "unsupported image type"))?;
    commit_image(dir, None, extension, mime, bytes, None).map(|saved| saved.name)
}

fn stored_upload(target: &Path, mime: &str, bytes: u64) -> Result<SavedUpload, Rejection> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            reject(
                StatusCode::INTERNAL_SERVER_ERROR,
                "couldn't save that image",
            )
        })?
        .to_owned();
    Ok(SavedUpload {
        path: target.to_string_lossy().into_owned(),
        name,
        mime: mime.to_owned(),
        bytes,
    })
}

fn write_new(dir: &File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::from(openat(
        dir,
        path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    use std::io::Write;
    file.write_all(bytes)?;
    file.sync_all()
}

async fn upload_file(State(uploads): State<Uploads>, request: Request) -> Response {
    let peer = match peer(&request, &uploads, Needs::Client) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let _slot = match upload_slot(&uploads) {
        Ok(slot) => slot,
        Err(refusal) => return refused(refusal),
    };
    let grant = request.extensions().get::<CompanionUploadGrant>().cloned();
    let (parts, body) = request.into_parts();
    let query = parts.uri.query();
    let upload = match upload_id(query_value(query, "uploadId").as_deref()) {
        Ok(upload) => upload,
        Err(refusal) => return refused(refusal),
    };
    let Some(raw_name) = query_value(query, "name") else {
        return refused(bad_request("name is required"));
    };
    let mime = normalized_mime(
        parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
    );
    match declared_length(&parts.headers) {
        Ok(None) => {}
        Ok(Some(declared)) if declared <= FILE_MAX_BYTES => {}
        Ok(Some(_)) => return refused(file_too_large()),
        Err(refusal) => return refused(refusal),
    }
    if mime == "application/vnd.xmind.workbook" {
        return refused(bad_request("XMind import is not supported in this fixture"));
    }
    let known = file_extension(&mime);
    let stored_mime = known.map_or("application/octet-stream", |_| mime.as_str());
    let storage_extension = known.unwrap_or(".bin");
    let name = match sanitized_name(&raw_name, &mime) {
        Ok(name) => name,
        Err(refusal) => return refused(refusal),
    };
    let guard = match upload {
        Some(ref id) => Some(lock_for(&uploads, id).await.lock_owned().await),
        None => None,
    };
    let _guard = guard;
    if let Some(id) = &upload
        && let Err(refusal) = upload_owner(&uploads, &format!("{id}{storage_extension}"), &peer)
    {
        return refused(refusal);
    }
    let name_hint = upload.clone();
    let stream = body.into_data_stream();
    let saved = stream_file(
        &uploads,
        grant.as_ref(),
        name_hint.as_deref(),
        &name,
        storage_extension,
        stored_mime,
        stream,
    )
    .await;
    match saved {
        Ok(saved) => {
            uploads.owners.lock().expect("upload owner lock").note(
                Path::new(&saved.path)
                    .file_name()
                    .expect("stored upload filename")
                    .to_string_lossy()
                    .into_owned(),
                peer,
            );
            (
                StatusCode::CREATED,
                Json(json!({
                    "path": saved.path,
                    "name": saved.name,
                    "mime": saved.mime,
                    "bytes": saved.bytes,
                })),
            )
                .into_response()
        }
        Err(refusal) => refused(refusal),
    }
}

async fn stream_file(
    uploads: &Uploads,
    grant: Option<&CompanionUploadGrant>,
    upload: Option<&str>,
    name: &str,
    extension: &str,
    mime: &str,
    stream: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
) -> Result<SavedUpload, Rejection> {
    let dir = &uploads.dir;
    let directory = ensure_dir(dir).map_err(|_| failed_save())?;
    if let Some(id) = upload {
        cleanup_partials_for_upload(&directory, id);
    }
    let id = upload
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let target = dir.join(format!("{id}{extension}"));
    if upload.is_some() && target.is_file() {
        return retry_file(&target, name, mime, stream).await;
    }
    if let Some(id) = upload
        && (conflicting_extension(&directory, id, extension, KNOWN_FILE_EXTENSIONS)
            || conflicting_extension(&directory, id, extension, KNOWN_IMAGE_EXTENSIONS))
    {
        drain(stream).await;
        return Err(reject(
            StatusCode::CONFLICT,
            "uploadId was already used for another content type",
        ));
    }
    receive_new(
        &directory,
        &uploads.quota,
        grant,
        &target,
        name,
        mime,
        stream,
    )
    .await
}

async fn drain(mut stream: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin) {
    while let Some(chunk) = stream.next().await {
        if chunk.is_err() {
            return;
        }
    }
}

async fn retry_file(
    target: &Path,
    name: &str,
    mime: &str,
    mut stream: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
) -> Result<SavedUpload, Rejection> {
    let mut hash = Sha256::new();
    let mut bytes: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| file_too_large_body())?;
        if chunk.is_empty() {
            continue;
        }
        bytes = bytes.saturating_add(chunk.len() as u64);
        if bytes > FILE_MAX_BYTES {
            return Err(file_too_large());
        }
        hash.update(&chunk);
    }
    if bytes == 0 {
        return Err(bad_request("empty file"));
    }
    let (existing_bytes, current) = digest(target).map_err(|_| not_regular())?;
    let incoming = format!("{:x}", hash.finalize());
    if existing_bytes != bytes || current != incoming {
        return Err(conflict(
            "uploadId was already used for different file bytes",
        ));
    }
    stored_upload(target, mime, bytes).map(|mut saved| {
        saved.name = name.to_owned();
        saved
    })
}

fn failed_save() -> Rejection {
    reject(StatusCode::INTERNAL_SERVER_ERROR, "couldn't save that file")
}

fn file_too_large_body() -> Rejection {
    bad_request("upload failed")
}

fn conflict(message: &str) -> Rejection {
    reject(StatusCode::CONFLICT, message)
}

fn not_regular() -> Rejection {
    conflict("attachment target exists and is not a regular file")
}

struct PartialUpload {
    directory: File,
    name: std::ffi::OsString,
}

impl Drop for PartialUpload {
    fn drop(&mut self) {
        let _ = unlinkat(&self.directory, &self.name, AtFlags::empty());
    }
}

async fn receive_new(
    directory: &File,
    quota: &tokio::sync::Mutex<()>,
    grant: Option<&CompanionUploadGrant>,
    target: &Path,
    name: &str,
    mime: &str,
    mut stream: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
) -> Result<SavedUpload, Rejection> {
    if store_usage(directory) > attachments_max_bytes() {
        drain(stream).await;
        return Err(store_full(attachments_max_bytes()));
    }
    let partial = partial_path(
        target.parent().expect("upload directory"),
        target
            .file_stem()
            .and_then(|id| id.to_str())
            .expect("upload id"),
    );
    let cleanup_directory = directory.try_clone().map_err(|_| failed_save())?;
    let file = File::from(
        openat(
            directory,
            partial.file_name().expect("upload filename"),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| failed_save())?,
    );
    let _partial = PartialUpload {
        directory: cleanup_directory,
        name: partial.file_name().expect("upload filename").to_owned(),
    };
    let file = tokio::fs::File::from_std(file);
    let mut file = file;
    let mut hash = Sha256::new();
    let mut bytes: u64 = 0;
    let mut failed: Option<Rejection> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => {
                failed = Some(file_too_large_body());
                break;
            }
        };
        if chunk.is_empty() {
            continue;
        }
        if bytes.saturating_add(chunk.len() as u64) > FILE_MAX_BYTES {
            failed = Some(file_too_large());
            break;
        }
        let _quota = quota.lock().await;
        if store_usage(directory).saturating_add(chunk.len() as u64) > attachments_max_bytes() {
            failed = Some(store_full(attachments_max_bytes()));
            break;
        }
        if file.write_all(&chunk).await.is_err() || file.flush().await.is_err() {
            failed = Some(failed_save());
            break;
        }
        bytes = bytes.saturating_add(chunk.len() as u64);
        hash.update(&chunk);
    }
    drop(file);
    if let Some(refusal) = failed {
        remove_upload(directory, &partial);
        return Err(refusal);
    }
    if bytes == 0 {
        remove_upload(directory, &partial);
        return Err(bad_request("empty file"));
    }
    if store_usage(directory) > attachments_max_bytes() {
        remove_upload(directory, &partial);
        return Err(store_full(attachments_max_bytes()));
    }
    if grant.is_some_and(|grant| !grant.is_authorized()) {
        return Err(reject(
            StatusCode::UNAUTHORIZED,
            "paired device was revoked",
        ));
    }
    match linkat(
        directory,
        partial.file_name().expect("upload filename"),
        directory,
        target.file_name().expect("upload filename"),
        AtFlags::empty(),
    )
    .map_err(io::Error::from)
    {
        Ok(()) => {
            remove_upload(directory, &partial);
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = tokio::task::spawn_blocking({
                let target = target.to_owned();
                move || digest(&target)
            })
            .await
            .unwrap_or_else(|_| Err(io::Error::other("join failed")));
            remove_upload(directory, &partial);
            let (existing_bytes, current) = existing.map_err(|_| not_regular())?;
            if existing_bytes != bytes || current != format!("{:x}", hash.finalize()) {
                return Err(conflict(
                    "uploadId was already used for different file bytes",
                ));
            }
        }
        Err(_) => {
            remove_upload(directory, &partial);
            return Err(failed_save());
        }
    }
    let mut saved = stored_upload(target, mime, bytes)?;
    saved.name = name.to_owned();
    Ok(saved)
}

/// What a move's attachment write refuses: its status and message, and whether the store is full.
#[derive(Debug)]
pub(in crate::workspace) struct NamedRefusal {
    pub status: StatusCode,
    pub message: String,
    pub full: bool,
}

fn named(status: StatusCode, message: &str) -> NamedRefusal {
    NamedRefusal {
        status,
        message: message.to_owned(),
        full: false,
    }
}

fn named_too_large() -> NamedRefusal {
    named(
        StatusCode::PAYLOAD_TOO_LARGE,
        &format!("attachments are limited to {FILE_MAX_BYTES} bytes"),
    )
}

fn named_full() -> NamedRefusal {
    let (status, message) = store_full(attachments_max_bytes());
    NamedRefusal {
        status,
        message,
        full: true,
    }
}

fn regular_here(directory: &File, name: &str) -> Option<bool> {
    statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
        .ok()
        .map(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
}

/// An attachment another computer's chats name, kept under that name: never over a file already here, never through a link,
/// and never leaving a partial file behind. `Ok(false)` when the same name was here already.
pub(in crate::workspace) async fn save_named(
    directory: &File,
    name: &str,
    expected: Option<u64>,
    mut stream: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
) -> Result<bool, NamedRefusal> {
    let not_regular = || {
        named(
            StatusCode::CONFLICT,
            "attachment target exists and is not a regular file",
        )
    };
    let failed = || named(StatusCode::INTERNAL_SERVER_ERROR, "couldn't save that file");
    if expected.is_some_and(|bytes| bytes > FILE_MAX_BYTES) {
        return Err(named_too_large());
    }
    if let Some(regular) = regular_here(directory, name) {
        if !regular {
            return Err(not_regular());
        }
        let mut bytes: u64 = 0;
        while let Some(Ok(chunk)) = stream.next().await {
            bytes = bytes.saturating_add(chunk.len() as u64);
            if bytes > FILE_MAX_BYTES {
                return Err(named_too_large());
            }
        }
        return match regular_here(directory, name) {
            None => Err(named(
                StatusCode::CONFLICT,
                "The attachment was removed during the retry. Retry the upload.",
            )),
            Some(false) => Err(not_regular()),
            Some(true) => Ok(false),
        };
    }
    if expected.is_some_and(|bytes| {
        bytes > 0 && store_usage(directory).saturating_add(bytes) > attachments_max_bytes()
    }) {
        return Err(named_full());
    }
    let partial = format!(
        ".openmaus-upload-{}-{}.partial",
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4()
    );
    let file = File::from(
        openat(
            directory,
            partial.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| failed())?,
    );
    let _partial = PartialUpload {
        directory: directory.try_clone().map_err(|_| failed())?,
        name: partial.clone().into(),
    };
    let mut file = tokio::fs::File::from_std(file);
    let mut bytes: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| named(StatusCode::BAD_REQUEST, "upload failed"))?;
        if bytes.saturating_add(chunk.len() as u64) > FILE_MAX_BYTES {
            return Err(named_too_large());
        }
        if store_usage(directory).saturating_add(chunk.len() as u64) > attachments_max_bytes() {
            return Err(named_full());
        }
        file.write_all(&chunk).await.map_err(|_| failed())?;
        bytes += chunk.len() as u64;
    }
    file.flush().await.map_err(|_| failed())?;
    drop(file);
    match linkat(
        directory,
        partial.as_str(),
        directory,
        name,
        AtFlags::empty(),
    ) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::EXIST) => match regular_here(directory, name) {
            Some(true) => Ok(false),
            _ => Err(not_regular()),
        },
        Err(_) => Err(failed()),
    }
}

fn outside_route(request: &Request, uploads: &Uploads) -> Option<Response> {
    let name = request.uri().path().rsplit('/').next().unwrap_or_default();
    if name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return None;
    }
    if let Err(response) = phone(&uploads.desktop, request.headers(), Needs::Admin) {
        return Some(*response);
    }
    Some(error(
        StatusCode::NOT_FOUND,
        format!("no route: {} {}", request.method(), request.uri().path()),
    ))
}

async fn download(State(uploads): State<Uploads>, request: Request) -> Response {
    if let Some(response) = outside_route(&request, &uploads) {
        return response;
    }
    if request.extensions().get::<CompanionRead>().is_none() {
        match phone(&uploads.desktop, request.headers(), Needs::Client) {
            Ok(Some(_)) => {}
            Ok(None) => {
                if let Err(refusal) = uploads.desktop.authorize_fixture_read(request.headers()) {
                    return crate::protocol::refusal_response(refusal);
                }
            }
            Err(response) => return *response,
        }
    }
    let name = request
        .uri()
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let Some((_, extension)) = split_stored_name(&name) else {
        return refused(not_found());
    };
    let Some(mime) = served_mime(extension) else {
        return refused(not_found());
    };
    let path = uploads.dir.join(&name);
    if path.parent() != Some(uploads.dir.as_path()) {
        return refused(not_found());
    }
    let file = match open_attachment(&path) {
        Ok(file) => file,
        Err(_) => return refused(not_found()),
    };
    let size = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(_) => return refused(not_found()),
    };
    let range = if mime.starts_with("audio/") {
        parse_audio_range(
            request
                .headers()
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok()),
            size,
        )
    } else {
        AudioRange::None
    };
    let (status, start, end) = match range {
        AudioRange::None => (StatusCode::OK, 0, size.saturating_sub(1)),
        AudioRange::Unsatisfiable => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}")).expect("range header"),
            );
            return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
        }
        AudioRange::Range { start, end } => (StatusCode::PARTIAL_CONTENT, start, end),
    };
    if size == 0 {
        let mut headers = download_headers(mime);
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(0));
        return (status, headers, Body::empty()).into_response();
    }
    let mut file = tokio::fs::File::from_std(file);
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return refused(not_found());
    }
    let mut headers = download_headers(mime);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start + 1));
    if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")).expect("range header"),
        );
    }
    let length = end - start + 1;
    let body = futures_util::stream::unfold((file, length), |(mut file, mut left)| async move {
        if left == 0 {
            return None;
        }
        let mut chunk = Vec::with_capacity(left.min(STREAM_CHUNK_BYTES) as usize);
        match tokio::io::AsyncReadExt::read_buf(
            &mut tokio::io::AsyncReadExt::take(&mut file, left),
            &mut chunk,
        )
        .await
        {
            Ok(0) => None,
            Ok(_) => {
                left -= chunk.len() as u64;
                Some((Ok::<_, Infallible>(Bytes::from(chunk)), (file, left)))
            }
            Err(_) => None,
        }
    });
    (status, headers, Body::from_stream(body)).into_response()
}

fn download_headers(mime: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers
}

fn not_found() -> Rejection {
    reject(StatusCode::NOT_FOUND, "no such attachment")
}

async fn discard(State(uploads): State<Uploads>, request: Request) -> Response {
    if let Some(response) = outside_route(&request, &uploads) {
        return response;
    }
    let peer = match peer(&request, &uploads, Needs::Client) {
        Ok(peer) => peer,
        Err(refusal) => return *refusal,
    };
    let name = request
        .uri()
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let Some(_) = split_stored_name(&name).filter(|(_, extension)| {
        !extension.is_empty()
            && extension.len() <= 10
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) else {
        return refused(not_found());
    };
    if !uploads
        .owners
        .lock()
        .expect("upload owner lock")
        .owns(&name, &peer)
    {
        return refused(not_found());
    }
    let lease = uploads.lease.clone().lock_owned().await;
    let quota = uploads.quota.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _quota = quota;
        match uploads.history.references_attachment(&name) {
            Ok(true) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "This file is already in a message, so it stays.",
                        "errorKey": "serverError.attachment.alreadyInMessage",
                    })),
                )
                    .into_response();
            }
            Ok(false) => (),
            Err(_) => {
                return refused(reject(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "couldn't discard that upload",
                ));
            }
        }
        let directory = match open(&uploads.dir, super::folder::DIR, Mode::empty()) {
            Ok(directory) => directory,
            Err(_) => return refused(not_found()),
        };
        let _ = unlinkat(directory, name.as_str(), AtFlags::empty());
        (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
    })
    .await
    .unwrap_or_else(|_| {
        refused(reject(
            StatusCode::INTERNAL_SERVER_ERROR,
            "couldn't discard that upload",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn state(dir: &Path) -> (Router, PathBuf) {
        let lease =
            omb_backend::workspace_lease::WorkspaceLease::acquire(dir).expect("fixture lease");
        let history = Arc::new(History::open(&lease).expect("history"));
        let lease = Arc::new(tokio::sync::Mutex::new(lease));
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        (
            router(desktop, dir, history, lease),
            dir.join("attachments"),
        )
    }

    fn owned(method: &str, uri: &str, content_type: &str, body: Vec<u8>) -> Request {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .expect("request")
    }

    async fn respond(
        router: Router,
        request: Request,
    ) -> (StatusCode, HeaderMap, serde_json::Value, Vec<u8>) {
        let response = router.oneshot(request).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, headers, json, bytes)
    }

    #[test]
    fn upload_ids_match_the_pinned_format() {
        assert!(valid_upload_id("01234567-89ab-4def-8aaa-0123456789ab"));
        assert_eq!(
            upload_id(Some("  01234567-89AB-1DEF-BAAA-0123456789AB  ")),
            Ok(Some("01234567-89ab-1def-baaa-0123456789ab".to_owned()))
        );
        for raw in [
            "",
            "not-a-uuid",
            "01234567-89ab-0def-8aaa-0123456789ab",
            "01234567-89ab-9def-8aaa-0123456789ab",
            "01234567-89ab-4def-0aaa-0123456789ab",
            "01234567-89ab-4def-8aaa-0123456789a",
            "0123456789ab4def8aaa0123456789ab",
            "01234567-89ab-4def-8aaa-0123456789ag",
        ] {
            assert!(!valid_upload_id(raw), "reject {raw}");
        }
    }

    #[test]
    fn shared_names_reject_paths_and_keep_short_extensions() {
        assert_eq!(
            sanitized_name("notes.txt", "text/plain").expect("name"),
            "notes.txt"
        );
        assert_eq!(
            sanitized_name("My Notes.PDF", "application/pdf").expect("name"),
            "My Notes.pdf"
        );
        assert_eq!(
            sanitized_name("archive", "application/octet-stream").expect("name"),
            "archive"
        );
        assert_eq!(
            sanitized_name("data.dump", "application/octet-stream").expect("name"),
            "data.dump"
        );
        for raw in [
            "../secret.txt",
            "..\\secret.txt",
            "..%2fsecret.txt",
            "..%5csecret.txt",
            "a/b.txt",
        ] {
            assert!(
                sanitized_name(raw, "text/plain").is_err(),
                "reject path {raw}"
            );
        }
        assert!(sanitized_name("", "text/plain").is_err());
        assert!(sanitized_name("...", "text/plain").is_err());
        assert!(sanitized_name(&"a".repeat(513), "text/plain").is_err());
    }

    #[test]
    fn declared_lengths_reject_non_integers() {
        let length = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_LENGTH, value.parse().expect("header"));
            declared_length(&headers)
        };
        assert_eq!(length("12"), Ok(Some(12)));
        assert_eq!(length("0"), Ok(Some(0)));
        for raw in ["abc", "-1", "12.5", "0x10", ""] {
            assert!(length(raw).is_err(), "reject {raw}");
        }
        let headers = HeaderMap::new();
        assert_eq!(declared_length(&headers), Ok(None));
    }

    #[test]
    fn audio_ranges_match_the_pinned_cases() {
        let size = 1000;
        let range = |header: Option<&str>| parse_audio_range(header, size);
        assert!(matches!(
            range(Some("bytes=0-499")),
            AudioRange::Range { start: 0, end: 499 }
        ));
        assert!(matches!(
            range(Some("bytes=400-")),
            AudioRange::Range {
                start: 400,
                end: 999
            }
        ));
        assert!(matches!(
            range(Some("bytes=-100")),
            AudioRange::Range {
                start: 900,
                end: 999
            }
        ));
        assert!(matches!(
            range(Some("bytes=990-5000")),
            AudioRange::Range {
                start: 990,
                end: 999
            }
        ));
        for raw in ["bytes=1000-", "bytes=-0"] {
            assert!(
                matches!(range(Some(raw)), AudioRange::Unsatisfiable),
                "unsatisfiable {raw}"
            );
        }
        for raw in [
            None,
            Some(""),
            Some("bytes=-"),
            Some("bytes=a-b"),
            Some("bytes=99-0"),
        ] {
            assert!(matches!(range(raw), AudioRange::None), "none {raw:?}");
        }
    }

    #[test]
    fn mime_tables_match_the_pinned_contract() {
        assert_eq!(image_extension("image/png"), Some(".png"));
        assert_eq!(image_extension("image/jpeg"), Some(".jpg"));
        assert_eq!(image_extension("image/svg+xml"), None);
        assert_eq!(file_extension("application/pdf"), Some(".pdf"));
        assert_eq!(file_extension("application/x-compressed-tar"), Some(".tgz"));
        assert_eq!(file_extension("text/html"), None);
        assert_eq!(served_mime("jpg"), Some("image/jpeg"));
        assert_eq!(served_mime("wav"), Some("audio/wav"));
        assert_eq!(served_mime("jpeg"), None);
        assert_eq!(served_mime("bin"), None);
    }

    #[tokio::test]
    async fn image_upload_round_trips_through_download_and_discard() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, attachments) = state(root.path());
        let png = vec![1, 2, 3, 4];
        let (status, _, body, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", png.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let path = body["path"].as_str().expect("path");
        assert_eq!(body["mime"], serde_json::json!("image/png"));
        assert_eq!(body["bytes"], serde_json::json!(4));
        let name = Path::new(path).file_name().expect("name");
        let stored = attachments.join(name);
        assert_eq!(stored, Path::new(path));
        assert_eq!(std::fs::read(&stored).expect("stored"), png);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&stored)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&attachments)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let get = Request::builder()
            .method("GET")
            .uri(format!("/api/attachments/{}", name.to_string_lossy()))
            .header(header::HOST, "127.0.0.1:9")
            .body(Body::empty())
            .expect("request");
        let (status, headers, _, bytes) = respond(router.clone(), get).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, png);
        assert_eq!(
            headers.get(header::CONTENT_TYPE).expect("type"),
            "image/png"
        );
        assert_eq!(
            headers.get(header::CACHE_CONTROL).expect("cache"),
            "private, no-store"
        );
        assert_eq!(
            headers.get("x-content-type-options").expect("nosniff"),
            "nosniff"
        );

        let delete = Request::builder()
            .method("DELETE")
            .uri(format!("/api/attachments/{}", name.to_string_lossy()))
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .body(Body::empty())
            .expect("request");
        let (status, _, body, _) = respond(router.clone(), delete).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({ "ok": true }));
        assert!(!stored.exists());

        let get = Request::builder()
            .method("GET")
            .uri(format!("/api/attachments/{}", name.to_string_lossy()))
            .header(header::HOST, "127.0.0.1:9")
            .body(Body::empty())
            .expect("request");
        let (status, _, _, _) = respond(router, get).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn attachment_reads_and_retries_refuse_symlinks() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, attachments) = state(root.path());
        std::fs::create_dir(&attachments).unwrap();
        let secret = root.path().join("secret");
        let bytes = b"private attachment target";
        std::fs::write(&secret, bytes).unwrap();
        for (id, extension, mime, uri) in [
            (
                "01234567-89ab-4def-8aaa-0123456789ab",
                "png",
                "image/png",
                "/api/attachments?uploadId=01234567-89ab-4def-8aaa-0123456789ab",
            ),
            (
                "11234567-89ab-4def-8aaa-0123456789ab",
                "mp3",
                "audio/mpeg",
                "/api/files?name=clip.mp3&uploadId=11234567-89ab-4def-8aaa-0123456789ab",
            ),
        ] {
            let name = format!("{id}.{extension}");
            let target = attachments.join(&name);
            std::os::unix::fs::symlink(&secret, &target).unwrap();
            let download = Request::builder()
                .uri(format!("/api/attachments/{name}"))
                .header(header::HOST, "127.0.0.1:9")
                .body(Body::empty())
                .unwrap();
            let (status, _, _, body) = respond(router.clone(), download).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "download {extension}");
            assert_ne!(body, bytes);
            let (status, _, _, _) =
                respond(router.clone(), owned("POST", uri, mime, bytes.to_vec())).await;
            assert_eq!(status, StatusCode::CONFLICT, "retry {extension}");
            assert!(
                std::fs::symlink_metadata(&target)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&secret).unwrap(), bytes);
        }
        assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn uploads_conflict_when_the_stored_name_is_not_a_regular_file() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, attachments) = state(root.path());
        std::fs::create_dir(&attachments).unwrap();
        let bytes = b"new bytes";
        for (id, extension, mime, uri) in [
            (
                "21234567-89ab-4def-8aaa-0123456789ab",
                "png",
                "image/png",
                "/api/attachments?uploadId=21234567-89ab-4def-8aaa-0123456789ab",
            ),
            (
                "31234567-89ab-4def-8aaa-0123456789ab",
                "mp3",
                "audio/mpeg",
                "/api/files?name=clip.mp3&uploadId=31234567-89ab-4def-8aaa-0123456789ab",
            ),
        ] {
            let target = attachments.join(format!("{id}.{extension}"));
            for kind in ["directory", "dangling"] {
                match kind {
                    "directory" => std::fs::create_dir(&target).unwrap(),
                    _ => std::os::unix::fs::symlink(root.path().join("missing"), &target).unwrap(),
                }
                let (status, _, _, _) =
                    respond(router.clone(), owned("POST", uri, mime, bytes.to_vec())).await;
                assert_eq!(status, StatusCode::CONFLICT, "{kind} {extension}");
                let kept = std::fs::symlink_metadata(&target).unwrap().file_type();
                assert_eq!(kept.is_dir(), kind == "directory", "{kind} {extension}");
                assert_eq!(kept.is_symlink(), kind == "dangling", "{kind} {extension}");
                if kind == "directory" {
                    std::fs::remove_dir(&target).unwrap();
                } else {
                    std::fs::remove_file(&target).unwrap();
                }
            }
        }
        assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn uploads_refuse_linked_directories_without_cleaning_or_writing_targets() {
        let root = tempfile::tempdir().unwrap();
        let (router, attachments) = state(root.path());
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &attachments).unwrap();
        let id = "01234567-89ab-4def-8aaa-0123456789ab";
        let partial = outside.join(format!(".openmaus-upload-{id}-sentinel.partial"));
        std::fs::write(&partial, b"private partial").unwrap();
        for (uri, mime) in [
            (format!("/api/attachments?uploadId={id}"), "image/png"),
            (
                format!("/api/files?name=note.txt&uploadId={id}"),
                "text/plain",
            ),
        ] {
            let (status, _, _, _) = respond(
                router.clone(),
                owned("POST", &uri, mime, b"new upload".to_vec()),
            )
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(std::fs::read(&partial).unwrap(), b"private partial");
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn upload_writes_stay_on_the_open_directory_after_replacement() {
        let root = tempfile::tempdir().unwrap();
        let attachments = root.path().join("attachments");
        let directory = ensure_dir(&attachments).unwrap();
        let preserved = root.path().join("preserved");
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::rename(&attachments, &preserved).unwrap();
        std::os::unix::fs::symlink(&outside, &attachments).unwrap();
        let id = "01234567-89ab-4def-8aaa-0123456789ab";
        let target = attachments.join(format!("{id}.txt"));
        let stream = futures_util::stream::iter([Ok(Bytes::from_static(b"new upload"))]);
        receive_new(
            &directory,
            &tokio::sync::Mutex::new(()),
            None,
            &target,
            "note.txt",
            "text/plain",
            stream,
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(
            std::fs::read(preserved.join(format!("{id}.txt"))).unwrap(),
            b"new upload"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn upload_slots_are_bounded_and_cancelled_bodies_release_them() {
        let root = tempfile::tempdir().unwrap();
        let (router, _) = state(root.path());
        let mut pending = Vec::new();
        for _ in 0..MAX_UPLOADS {
            let (ready, polled) = tokio::sync::oneshot::channel();
            let request = Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .header(header::HOST, "127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", OWNER)
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from_stream(futures_util::stream::once(async move {
                    ready.send(()).unwrap();
                    std::future::pending::<Result<Bytes, io::Error>>().await
                })))
                .unwrap();
            pending.push(tokio::spawn(respond(router.clone(), request)));
            tokio::time::timeout(std::time::Duration::from_secs(1), polled)
                .await
                .unwrap()
                .unwrap();
        }
        let (status, _, _, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", vec![1]),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        for task in pending {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
        let (status, _, _, _) = respond(
            router,
            owned("POST", "/api/attachments", "image/png", vec![1]),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn a_named_attachment_is_kept_whole_and_never_over_what_is_there() {
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        let ok = |parts: &[&'static [u8]]| {
            futures_util::stream::iter(
                parts
                    .iter()
                    .map(|part| Ok::<_, axum::Error>(Bytes::from_static(part)))
                    .collect::<Vec<_>>(),
            )
        };
        assert!(
            save_named(&directory, "a.png", Some(4), ok(&[b"ab", b"cd"]))
                .await
                .unwrap()
        );
        assert!(
            !save_named(&directory, "a.png", None, ok(&[b"zz"]))
                .await
                .unwrap()
        );
        assert_eq!(std::fs::read(root.path().join("a.png")).unwrap(), b"abcd");
        std::fs::create_dir(root.path().join("d.png")).unwrap();
        let refused = save_named(&directory, "d.png", None, ok(&[b"x"]))
            .await
            .unwrap_err();
        assert_eq!(refused.status, StatusCode::CONFLICT);
        let broken = futures_util::stream::iter([
            Ok::<_, axum::Error>(Bytes::from_static(b"ab")),
            Err(axum::Error::new(io::Error::other("hang-up"))),
        ]);
        assert!(save_named(&directory, "b.png", None, broken).await.is_err());
        let left: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            !left
                .iter()
                .any(|name| name == "b.png" || name.ends_with(".partial")),
            "{left:?}"
        );
    }

    #[tokio::test]
    async fn a_named_attachment_that_does_not_fit_is_refused_as_full_and_leaves_no_partial() {
        let root = tempfile::tempdir().unwrap();
        let directory = File::open(root.path()).unwrap();
        File::create(root.path().join("filler.bin"))
            .unwrap()
            .set_len(attachments_max_bytes() - 6)
            .unwrap();
        let body = || {
            futures_util::stream::iter([Ok::<_, axum::Error>(Bytes::from_static(b"0123456789"))])
        };
        let declared = save_named(&directory, "a.png", Some(10), body())
            .await
            .unwrap_err();
        assert!(declared.full && declared.status == StatusCode::INSUFFICIENT_STORAGE);
        let streamed = save_named(&directory, "b.png", None, body())
            .await
            .unwrap_err();
        assert!(streamed.full);
        assert!(
            save_named(
                &directory,
                "c.png",
                Some(3),
                futures_util::stream::iter([Ok::<_, axum::Error>(Bytes::from_static(b"abc"))])
            )
            .await
            .unwrap()
        );
        assert!(!root.path().join("a.png").exists() && !root.path().join("b.png").exists());
        let partials = std::fs::read_dir(root.path())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".partial")
            })
            .count();
        assert_eq!(partials, 0);
    }

    #[tokio::test]
    async fn streaming_quota_includes_other_partial_uploads_and_cancellation_cleans_them() {
        let root = tempfile::tempdir().unwrap();
        let (router, attachments) = state(root.path());
        std::fs::create_dir(&attachments).unwrap();
        let filler = File::create(attachments.join("filler.bin")).unwrap();
        filler.set_len(attachments_max_bytes() - 6).unwrap();
        let (ready, first_chunk) = tokio::sync::oneshot::channel();
        let stream = futures_util::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"abc"))])
            .chain(futures_util::stream::once(async move {
                ready.send(()).unwrap();
                std::future::pending::<Result<Bytes, io::Error>>().await
            }));
        let request = Request::builder()
            .method("POST")
            .uri("/api/files?name=first.txt")
            .header(header::HOST, "127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from_stream(stream))
            .unwrap();
        let pending = tokio::spawn(respond(router.clone(), request));
        tokio::time::timeout(std::time::Duration::from_secs(1), first_chunk)
            .await
            .unwrap()
            .unwrap();
        let (status, _, _, _) = respond(
            router.clone(),
            owned(
                "POST",
                "/api/files?name=second.txt",
                "text/plain",
                b"def".to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let stream = futures_util::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"x"))])
            .chain(futures_util::stream::pending());
        let request = Request::builder()
            .method("POST")
            .uri("/api/files?name=third.txt")
            .header(header::HOST, "127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from_stream(stream))
            .unwrap();
        let mut third = tokio::spawn(respond(router, request));
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut third).await;
        if result.is_err() {
            third.abort();
        }
        let (status, _, _, _) = result
            .expect("quota refusal must precede the next body chunk")
            .unwrap();
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
        let directory = ensure_dir(&attachments).unwrap();
        assert_eq!(store_usage(&directory), attachments_max_bytes());
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        assert_eq!(store_usage(&directory), attachments_max_bytes() - 3);
        assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn discard_waits_for_leased_message_publication() {
        let root = tempfile::tempdir().unwrap();
        let database = rusqlite::Connection::open(root.path().join("messages.db")).unwrap();
        database
            .execute_batch("CREATE TABLE messages(thread_id TEXT, id TEXT, kind TEXT, json TEXT)")
            .unwrap();
        let lease = Arc::new(tokio::sync::Mutex::new(
            WorkspaceLease::acquire(root.path()).unwrap(),
        ));
        let history = Arc::new(History::open(&*lease.lock().await).unwrap());
        let router = router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            root.path(),
            history,
            lease.clone(),
        );
        let (status, _, saved, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", vec![1]),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let path = saved["path"].as_str().unwrap();
        let name = Path::new(path).file_name().unwrap().to_str().unwrap();
        let held = lease.lock().await;
        let request = owned(
            "DELETE",
            &format!("/api/attachments/{name}"),
            "",
            Vec::new(),
        );
        let mut pending = tokio::spawn(respond(router, request));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut pending)
                .await
                .is_err()
        );
        database.execute(
            "INSERT INTO messages(thread_id, id, kind, json) VALUES ('thread', 'message', 'text', ?1)",
            [json!({ "attachments": [{ "path": format!("/api/attachments/{name}") }] }).to_string()],
        ).unwrap();
        drop(held);
        let (status, _, _, _) = pending.await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(Path::new(path).is_file());
    }

    #[test]
    fn attachment_reads_refuse_linked_directories_and_bound_existing_files() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("attachments");
        let linked = root.path().join("linked");
        std::fs::create_dir(&directory).unwrap();
        std::os::unix::fs::symlink(&directory, &linked).unwrap();
        let name = "01234567-89ab-4def-8aaa-0123456789ab.png";
        std::fs::write(directory.join(name), b"image").unwrap();
        assert!(open_attachment(&linked.join(name)).is_err());
        assert_eq!(read_image(&directory.join(name)).unwrap(), b"image");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(directory.join(name))
            .unwrap();
        file.set_len(IMAGE_MAX_BYTES + 1).unwrap();
        assert!(read_image(&directory.join(name)).is_err());
        file.set_len(FILE_MAX_BYTES + 1).unwrap();
        assert!(open_attachment(&directory.join(name)).is_ok());
        assert!(digest(&directory.join(name)).is_err());
    }

    #[tokio::test]
    async fn uploads_require_the_desktop_owner() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let anonymous = Request::builder()
            .method("POST")
            .uri("/api/attachments")
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header(header::CONTENT_TYPE, "image/png")
            .body(Body::from(vec![1, 2, 3]))
            .expect("request");
        let (status, _, _, _) = respond(router.clone(), anonymous).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let forged = Request::builder()
            .method("POST")
            .uri("/api/attachments")
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", "b".repeat(43))
            .header(header::CONTENT_TYPE, "image/png")
            .body(Body::from(vec![1, 2, 3]))
            .expect("request");
        let (status, _, _, _) = respond(router.clone(), forged).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let cross_origin = Request::builder()
            .method("POST")
            .uri("/api/files?name=note.txt")
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "https://untrusted.invalid")
            .header("x-openmausbot-desktop-owner", OWNER)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(vec![1, 2, 3]))
            .expect("request");
        let (status, _, _, _) = respond(router, cross_origin).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn upload_validation_matches_the_pinned_statuses() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let png = vec![7; 8];
        let cases: Vec<(&str, &str, &str, Vec<u8>, StatusCode)> = vec![
            (
                "POST",
                "/api/attachments?uploadId=bad",
                "image/png",
                png.clone(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/attachments",
                "text/plain",
                png.clone(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/attachments",
                "image/png",
                vec![],
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/files",
                "text/plain",
                vec![1],
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/files?name=../evil.txt",
                "text/plain",
                vec![1],
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/api/files?name=map.xmind",
                "application/vnd.xmind.workbook",
                vec![1],
                StatusCode::BAD_REQUEST,
            ),
        ];
        for (method, uri, content_type, body, status) in cases {
            let (actual, _, _, _) =
                respond(router.clone(), owned(method, uri, content_type, body)).await;
            assert_eq!(actual, status, "for {method} {uri}");
        }

        let big = Request::builder()
            .method("POST")
            .uri("/api/attachments")
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CONTENT_LENGTH, (IMAGE_MAX_BYTES + 1).to_string())
            .body(Body::from(vec![9; 16]))
            .expect("request");
        let (status, _, _, _) = respond(router.clone(), big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        let over = owned(
            "POST",
            "/api/attachments",
            "image/png",
            vec![9; IMAGE_MAX_BYTES as usize + 1],
        );
        let (status, _, _, _) = respond(router.clone(), over).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn upload_ids_stay_stable_across_retries() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let id = "01234567-89ab-4def-8aaa-0123456789ab";
        let png = vec![1, 2, 3];
        let uri = format!("/api/attachments?uploadId={id}");
        let (status, _, first, _) = respond(
            router.clone(),
            owned("POST", &uri, "image/png", png.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _, repeat, _) =
            respond(router.clone(), owned("POST", &uri, "image/png", png)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(first["path"], repeat["path"]);

        let (status, _, _, _) = respond(
            router.clone(),
            owned("POST", &uri, "image/png", vec![4, 5, 6]),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _, _, _) = respond(
            router.clone(),
            owned("POST", &uri, "image/gif", vec![4, 5, 6]),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let file_id = "11234567-89ab-4def-8aaa-0123456789ab";
        let file_uri = format!("/api/files?name=note.txt&uploadId={file_id}");
        let (status, _, saved, _) = respond(
            router.clone(),
            owned("POST", &file_uri, "text/plain", b"hello".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(saved["name"], serde_json::json!("note.txt"));
        assert_eq!(saved["mime"], serde_json::json!("text/plain"));
        let (status, _, again, _) = respond(
            router.clone(),
            owned("POST", &file_uri, "text/plain", b"hello".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(saved["path"], again["path"]);
        let (status, _, _, _) = respond(
            router,
            owned("POST", &file_uri, "text/plain", b"other".to_vec()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn generic_files_keep_a_short_extension_and_streams() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, attachments) = state(root.path());
        let (status, _, saved, _) = respond(
            router.clone(),
            owned(
                "POST",
                "/api/files?name=report.pdf",
                "application/pdf",
                b"%PDF-1.4".to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(saved["mime"], serde_json::json!("application/pdf"));
        assert_eq!(saved["bytes"], serde_json::json!(8));
        let name = Path::new(saved["path"].as_str().expect("path"))
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        assert!(name.ends_with(".pdf"), "keeps the type extension");
        assert_eq!(
            std::fs::read(attachments.join(&name)).expect("stored"),
            b"%PDF-1.4"
        );

        let (status, _, saved, _) = respond(
            router,
            owned(
                "POST",
                "/api/files?name=blob",
                "application/x-unknown",
                b"data".to_vec(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(saved["mime"], serde_json::json!("application/octet-stream"));
        assert_eq!(
            Path::new(saved["path"].as_str().expect("path"))
                .extension()
                .expect("stored extension"),
            "bin"
        );
    }

    #[tokio::test]
    async fn stored_names_never_escape_the_attachments_dir() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        for uri in [
            "/api/attachments/../config.json",
            "/api/attachments/..%2Fconfig.json",
            "/api/attachments/sub/photo.jpg",
            "/api/attachments/photo",
            "/api/attachments/.hidden",
            "/api/attachments/photo.jpeg",
            "/api/attachments/abc.PNG",
            "/api/attachments/abc.png.",
        ] {
            let get = Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::HOST, "127.0.0.1:9")
                .body(Body::empty())
                .expect("request");
            let (status, _, _, _) = respond(router.clone(), get).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "for {uri}");
        }
    }

    #[cfg(feature = "companion-direct")]
    #[tokio::test]
    async fn discards_require_the_uploader() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let (status, _, saved, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", vec![5; 8]),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let name = Path::new(saved["path"].as_str().expect("path"))
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let uri = format!("/api/attachments/{name}");

        let stranger = Request::builder()
            .method("DELETE")
            .uri(&uri)
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .extension(CompanionUpload(()))
            .extension(CompanionDevice("phone-one".into()))
            .body(Body::empty())
            .expect("request");
        let (status, _, _, _) = respond(router.clone(), stranger).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let discard = Request::builder()
            .method("DELETE")
            .uri(&uri)
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .body(Body::empty())
            .expect("request");
        let (status, _, body, _) = respond(router.clone(), discard).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({ "ok": true }));
    }

    #[tokio::test]
    async fn discards_refuse_files_named_by_a_message() {
        let root = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(root.path().join("attachments")).expect("attachments dir");
        let database = rusqlite::Connection::open(root.path().join("messages.db")).expect("db");
        database
            .execute_batch("CREATE TABLE messages(thread_id TEXT, id TEXT, kind TEXT, json TEXT)")
            .expect("schema");
        let (router, _) = state(root.path());
        let (status, _, saved, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", vec![6; 8]),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let name = Path::new(saved["path"].as_str().expect("path"))
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        database
            .execute(
                "INSERT INTO messages(thread_id, id, kind, json) VALUES (?1, ?2, ?3, ?4)",
                (
                    "thread",
                    "message",
                    "text",
                    format!("{{\"attachments\":[{{\"path\":\"/api/attachments/{name}\"}}]}}"),
                ),
            )
            .expect("insert");
        drop(database);
        let discard = Request::builder()
            .method("DELETE")
            .uri(format!("/api/attachments/{name}"))
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .body(Body::empty())
            .expect("request");
        let (status, _, body, _) = respond(router, discard).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body,
            serde_json::json!({
                "error": "This file is already in a message, so it stays.",
                "errorKey": "serverError.attachment.alreadyInMessage",
            })
        );
    }

    #[tokio::test]
    async fn names_pinned_node_cannot_store_are_not_served_or_discarded() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, attachments) = state(root.path());
        let (status, _, _, _) = respond(
            router.clone(),
            owned("POST", "/api/attachments", "image/png", vec![1, 2, 3]),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        for name in [
            "Photo_1.PNG",
            "photo.PNG",
            "photo_1.png",
            "photo.jpeg",
            "note_1.txt",
        ] {
            std::fs::write(attachments.join(name), b"kept").expect("planted file");
        }
        let request = |method: &str, name: &str| {
            Request::builder()
                .method(method)
                .uri(format!("/api/attachments/{name}"))
                .header(header::HOST, "127.0.0.1:9")
                .header(header::ORIGIN, "http://127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", OWNER)
                .body(Body::empty())
                .expect("request")
        };
        for name in ["Photo_1.PNG", "photo.PNG", "photo_1.png", "photo.jpeg"] {
            let (status, _, body, _) = respond(router.clone(), request("GET", name)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {name}");
            assert_eq!(body, serde_json::json!({ "error": "no such attachment" }));
        }
        for name in ["note_1.txt", "Photo_1.PNG"] {
            let (status, _, body, _) = respond(router.clone(), request("DELETE", name)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "DELETE {name}");
            assert_eq!(body, serde_json::json!({ "error": "no such attachment" }));
            assert!(attachments.join(name).exists(), "{name} stays");
        }
    }

    #[tokio::test]
    async fn voice_notes_support_byte_ranges() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let audio: Vec<u8> = (0..1000u32).map(|value| (value % 251) as u8).collect();
        let (status, _, saved, _) = respond(
            router.clone(),
            owned(
                "POST",
                "/api/files?name=note.mp3",
                "audio/mpeg",
                audio.clone(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let name = Path::new(saved["path"].as_str().expect("path"))
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        assert!(name.ends_with(".mp3"));

        let ranged = Request::builder()
            .method("GET")
            .uri(format!("/api/attachments/{name}"))
            .header(header::HOST, "127.0.0.1:9")
            .header(header::RANGE, "bytes=100-199")
            .body(Body::empty())
            .expect("request");
        let (status, headers, _, bytes) = respond(router.clone(), ranged).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes, audio[100..200]);
        assert_eq!(
            headers.get(header::CONTENT_RANGE).expect("range"),
            &format!("bytes 100-199/{}", audio.len())
        );

        let past_end = Request::builder()
            .method("GET")
            .uri(format!("/api/attachments/{name}"))
            .header(header::HOST, "127.0.0.1:9")
            .header(header::RANGE, "bytes=99999-")
            .body(Body::empty())
            .expect("request");
        let (status, headers, _, _) = respond(router, past_end).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            headers.get(header::CONTENT_RANGE).expect("range"),
            &format!("bytes */{}", audio.len())
        );
    }

    #[cfg(feature = "companion-direct")]
    #[tokio::test]
    async fn companion_devices_cannot_claim_or_discard_each_others_uploads() {
        let root = tempfile::tempdir().unwrap();
        let (router, _) = state(root.path());
        let id = "01234567-89ab-4def-8aaa-0123456789ab";
        for (uri, mime, extension) in [
            (
                format!("/api/attachments?uploadId={id}"),
                "image/png",
                "png",
            ),
            (
                format!("/api/files?name=clip.mp3&uploadId={id}"),
                "audio/mpeg",
                "mp3",
            ),
        ] {
            let phone_request = |method: &str, uri: &str, device: &str, bytes: Vec<u8>| {
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::HOST, "127.0.0.1:9")
                    .header(header::CONTENT_TYPE, mime)
                    .extension(CompanionUpload(()))
                    .extension(CompanionDevice(device.to_owned()))
                    .body(Body::from(bytes))
                    .unwrap()
            };
            let (status, _, saved, _) = respond(
                router.clone(),
                phone_request("POST", &uri, "phone-one", vec![1]),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let (status, _, _, _) = respond(
                router.clone(),
                phone_request("POST", &uri, "phone-two", vec![1]),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let discard = format!("/api/attachments/{id}.{extension}");
            let (status, _, _, _) = respond(
                router.clone(),
                phone_request("DELETE", &discard, "phone-two", Vec::new()),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(Path::new(saved["path"].as_str().unwrap()).is_file());
            let (status, _, _, _) = respond(
                router.clone(),
                phone_request("DELETE", &discard, "phone-one", Vec::new()),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
    }

    #[cfg(feature = "companion-direct")]
    #[tokio::test]
    async fn companion_uploads_belong_to_the_companion() {
        let root = tempfile::tempdir().expect("temp dir");
        let (router, _) = state(root.path());
        let phone = Request::builder()
            .method("POST")
            .uri("/api/attachments")
            .header(header::HOST, "127.0.0.1:9")
            .header(header::CONTENT_TYPE, "image/png")
            .extension(CompanionUpload(()))
            .extension(CompanionDevice("phone-one".into()))
            .body(Body::from(vec![8; 8]))
            .expect("request");
        let (status, _, saved, _) = respond(router.clone(), phone).await;
        assert_eq!(status, StatusCode::CREATED);
        let name = Path::new(saved["path"].as_str().expect("path"))
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();

        let desktop = Request::builder()
            .method("DELETE")
            .uri(format!("/api/attachments/{name}"))
            .header(header::HOST, "127.0.0.1:9")
            .header(header::ORIGIN, "http://127.0.0.1:9")
            .header("x-openmausbot-desktop-owner", OWNER)
            .body(Body::empty())
            .expect("request");
        let (status, _, _, _) = respond(router.clone(), desktop).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let phone = Request::builder()
            .method("DELETE")
            .uri(format!("/api/attachments/{name}"))
            .header(header::HOST, "127.0.0.1:9")
            .extension(CompanionUpload(()))
            .extension(CompanionDevice("phone-one".into()))
            .body(Body::empty())
            .expect("request");
        let (status, _, body, _) = respond(router, phone).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({ "ok": true }));
    }
}
