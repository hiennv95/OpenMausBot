//! `/api/workspace-backup/*` of pinned Node (server/workspace-backup-http.ts), for the desktop owner and admin sessions.

use super::maintenance::{Maintenance, Refused};
use crate::desktop::Desktop;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use futures_util::StreamExt;
use omb_backend::json_input;
use omb_backend::workspace_backup::{
    BackupError, ExportOptions, commit_pending, create_cancellable, read_last, remove_job, stage,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

mod jobs;

const PREFIX: &str = "/api/workspace-backup/";
const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024 * 1024 + 256 * 1024 * 1024;
const MAX_CLIENT_STATE_BYTES: usize = 2 * 1024 * 1024;
const EXPIRES: Duration = Duration::from_secs(60 * 60);
const EXPORT_MAX: Duration = Duration::from_secs(6 * 60 * 60);
const SWEEP: Duration = Duration::from_secs(60);
const UPLOAD_ROOM_FACTOR: u64 = 3;
const NO_ROOM_TEXT: &str = "The disk ran out of room. Making a backup needs free space of about twice the size of the data it holds, and importing one about three times its size. Free some space and try again.";
const DISK_TEXT: &str = "The server could not read or write the backup's files. Try again.";
const BUSY_TEXT: &str = "Another backup operation is in progress. Wait for it to finish.";
const GONE_TEXT: &str =
    "This backup has expired or belongs to another session. Select the file again.";
const CLIENT_KEYS: [&str; 16] = [
    "omb-drafts",
    "omb-draft-attachments",
    "omb-draft-send-ids",
    "omb-draft-channel-modes",
    "omb-skin",
    "omb-show-threads",
    "omb-show-run-card",
    "omb-send-key",
    "omb-color-user-bubbles",
    "omb-chat-width",
    "openmausbot.sidebarDensity",
    "openmausbot.sidebarToolsLayout",
    "openmausbot.sidebarCollapsedSections.v1",
    "openmausbot.sidebarSectionOrder.v1",
    "omb-analytics-opt-out",
    "openmausbot.remote-voice.v1",
];

struct Failure(StatusCode, Value);

fn fail(status: u16, message: &str) -> Failure {
    Failure(
        StatusCode::from_u16(status).expect("route status"),
        json!({ "error": message }),
    )
}

impl From<BackupError> for Failure {
    fn from(error: BackupError) -> Self {
        let text = match &error {
            BackupError::Io(io) if matches!(io.raw_os_error(), Some(28 | 69 | 122)) => {
                NO_ROOM_TEXT.to_owned()
            }
            BackupError::Io(_) => DISK_TEXT.to_owned(),
            other => other.to_string(),
        };
        fail(400, &text)
    }
}

impl From<Refused> for Failure {
    fn from((status, body): Refused) -> Self {
        Failure(status, body)
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        BackupError::Io(error).into()
    }
}

type R<T> = Result<T, Failure>;

/// Who asked, kept so a job can ask again whether they still may.
#[derive(Clone)]
struct Who {
    method: Method,
    headers: HeaderMap,
    owner: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Download,
    Uploading,
    Upload,
    Staged,
}

struct Artifact {
    owner: String,
    kind: Kind,
    path: Option<PathBuf>,
    summary: Option<Value>,
    expires: Instant,
    opening: bool,
    /// A job's file stays for its whole time, whatever its owner makes next.
    keep: bool,
    part: Option<jobs::Part>,
    /// Tells this artifact from a later one under the same id.
    token: uuid::Uuid,
}

impl Artifact {
    fn new(owner: &str, kind: Kind, path: Option<PathBuf>, summary: Option<Value>) -> Self {
        Self {
            owner: owner.to_owned(),
            kind,
            path,
            summary,
            expires: Instant::now() + EXPIRES,
            opening: false,
            keep: false,
            part: None,
            token: uuid::Uuid::new_v4(),
        }
    }

    /// Its file is being written or read, so whoever does that removes it.
    fn in_use(&self) -> bool {
        self.opening || self.part.as_ref().is_some_and(|part| part.writing)
    }
}

struct Inner {
    artifacts: HashMap<String, Artifact>,
    operating: bool,
    exports: HashMap<String, jobs::Export>,
    previews: HashMap<String, Value>,
}

/// Closes the bots' Data databases so the copy holds each one whole, as pinned Node's `releaseDataForBackup` does.
#[cfg(feature = "data")]
static RELEASE_DATA: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

#[cfg(feature = "data")]
pub(crate) fn release_data_before_backup(release: impl Fn() + Send + Sync + 'static) {
    let _ = RELEASE_DATA.set(Box::new(release));
}

pub(super) struct Backups {
    desktop: Arc<Desktop>,
    maintenance: Arc<Maintenance>,
    dir: PathBuf,
    app_version: String,
    restored: Value,
    inner: Mutex<Inner>,
}

pub(crate) fn router(
    desktop: Arc<Desktop>,
    maintenance: Arc<Maintenance>,
    dir: PathBuf,
    started: Value,
) -> Router {
    let restored = if started["restored"] == true || started["rolledBack"] == true {
        started
    } else {
        read_last(&dir).ok().flatten().unwrap_or(started)
    };
    let backups = Arc::new(Backups {
        desktop,
        maintenance,
        dir,
        app_version: super::first_bot::WRITTEN_BY.to_owned(),
        restored,
        inner: Mutex::new(Inner {
            artifacts: HashMap::new(),
            operating: false,
            exports: HashMap::new(),
            previews: HashMap::new(),
        }),
    });
    backups.reclaim();
    let sweeper = Arc::downgrade(&backups);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP);
        loop {
            tick.tick().await;
            let Some(backups) = sweeper.upgrade() else {
                break;
            };
            backups.expire();
        }
    });
    Router::new()
        .route(
            "/api/workspace-backup/{*rest}",
            any(serve).with_state(backups.clone()),
        )
        .route(PREFIX, any(serve).with_state(backups))
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (status, Json(body.clone())).into_response()
}

fn valid_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_hexdigit);
    let dashes = [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-');
    if text.eq_ignore_ascii_case("ffffffff-ffff-ffff-ffff-ffffffffffff")
        || text == "00000000-0000-0000-0000-000000000000"
    {
        return true;
    }
    dashes
        && hex(0..8)
        && hex(9..13)
        && (b'1'..=b'8').contains(&bytes[14])
        && hex(15..18)
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
        && hex(20..23)
        && hex(24..36)
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn invalid(expected: &str, value: Option<&Value>) -> Failure {
    fail(
        400,
        &format!(
            "Invalid input: expected {expected}, received {}",
            received(value)
        ),
    )
}

/// The first problem zod finds in a body, in the order of the schema's keys.
fn object(body: &Value) -> R<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| invalid("object", Some(body)))
}

fn password(map: &Map<String, Value>) -> R<String> {
    match map.get("password") {
        Some(Value::String(text)) if text.chars().count() < 12 => {
            Err(fail(400, "Use a password of at least 12 characters."))
        }
        Some(Value::String(text)) if text.chars().count() > 1024 => Err(fail(
            400,
            "Too big: expected string to have <=1024 characters",
        )),
        Some(Value::String(text)) => Ok(text.clone()),
        other => Err(invalid("string", other)),
    }
}

fn uuid_field(map: &Map<String, Value>, key: &str) -> R<String> {
    match map.get(key) {
        Some(Value::String(text)) if valid_uuid(text) => Ok(text.clone()),
        Some(Value::String(_)) => Err(fail(400, "Invalid UUID")),
        other => Err(invalid("string", other)),
    }
}

async fn read_body(body: Body, limit: usize) -> R<Value> {
    let bytes = axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| fail(413, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    json_input::from_slice(&bytes).map_err(|_| fail(400, "invalid JSON body"))
}

fn free_bytes(directory: &Path) -> Option<u64> {
    let disk = rustix::fs::statvfs(directory).ok()?;
    Some(disk.f_bavail.saturating_mul(disk.f_bsize))
}

impl Backups {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Node's `authorized`: an admin session, or the desktop owner; the owner key tells who started what.
    fn authorize(
        &self,
        headers: &HeaderMap,
        method: &Method,
    ) -> Result<(String, Option<crate::standalone_sessions::SessionRead>), Box<Response>> {
        let reading = matches!(*method, Method::GET | Method::HEAD);
        if let Some(sessions) = self.desktop.session_authority() {
            let session = if reading {
                sessions.read_workspace_session(headers, true)
            } else {
                sessions.write_admin_session(headers)
            };
            if let Some(session) = session? {
                return Ok((session.id().to_owned(), Some(session)));
            }
        }
        let gate = if reading {
            self.desktop.authorize_read(headers).map(drop)
        } else {
            self.desktop.authorize_write(headers)
        };
        gate.map_err(|refusal| Box::new(crate::protocol::refusal_response(refusal)))?;
        Ok(("local-owner".to_owned(), None))
    }

    fn check(&self, who: &Who) -> R<()> {
        match self.authorize(&who.headers, &who.method) {
            Ok((current, _)) if current == who.owner => Ok(()),
            _ => Err(changed_failure()),
        }
    }

    fn expire(&self) {
        let now = Instant::now();
        let gone: Vec<(String, Artifact)> = {
            let mut inner = self.lock();
            let ids: Vec<String> = inner
                .artifacts
                .iter()
                .filter(|(_, a)| a.expires <= now && !a.in_use())
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| inner.artifacts.remove(&id).map(|a| (id, a)))
                .collect()
        };
        for (id, artifact) in gone {
            self.discard(&id, &artifact);
        }
    }

    /// Removes what an artifact no longer held left on the disk.
    fn discard(&self, id: &str, artifact: &Artifact) {
        if artifact.in_use() {
            if let Some(part) = &artifact.part {
                part.stop.notify_one();
            }
            return;
        }
        if let Some(path) = &artifact.path {
            self.unlink(path);
        }
        if !matches!(artifact.kind, Kind::Upload | Kind::Uploading) {
            let _ = remove_job(&self.dir, id);
        }
    }

    /// Lets go of one artifact and its file; false when it already went.
    fn forget(&self, id: &str, token: uuid::Uuid) -> bool {
        let gone = {
            let mut inner = self.lock();
            let held = inner.artifacts.get(id).is_some_and(|a| a.token == token);
            held.then(|| inner.artifacts.remove(id)).flatten()
        };
        gone.inspect(|artifact| self.discard(id, artifact))
            .is_some()
    }

    /// Unless an upload begun since under the same id holds the file now.
    fn unlink(&self, path: &Path) {
        let held = |artifact: &Artifact| artifact.path.as_deref() == Some(path);
        if !self.lock().artifacts.values().any(held) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// The writing or reading of an upload's file has ended: the file goes now if its artifact went meanwhile.
    fn settle(&self, id: &str, token: uuid::Uuid, path: &Path) {
        let kept = {
            let mut inner = self.lock();
            let held = inner.artifacts.get_mut(id).filter(|a| a.token == token);
            held.map(|artifact| {
                artifact.opening = false;
                if let Some(part) = &mut artifact.part {
                    part.writing = false;
                }
            })
        };
        if kept.is_none() {
            self.unlink(path);
        }
    }

    /// Job folders and upload files an earlier server left: only old app-named jobs, never safety copies or restore state.
    fn reclaim(&self) {
        let root = self.dir.join(".backups");
        let Ok(meta) = std::fs::symlink_metadata(&root) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_job = name.len() == 36
                && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                && entry.file_type().is_ok_and(|t| t.is_dir());
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age >= EXPIRES);
            if is_job && old {
                let _ = remove_job(&self.dir, &name);
            }
        }
        let uploads = root.join("uploads");
        if std::fs::symlink_metadata(&uploads).is_ok_and(|m| m.is_dir()) {
            let held: Vec<PathBuf> = self
                .lock()
                .artifacts
                .values()
                .filter_map(|a| a.path.clone())
                .collect();
            for entry in std::fs::read_dir(&uploads).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".ombbackup") && name.len() == 46 && !held.contains(&entry.path())
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }

    fn get(&self, id: &str, owner: &str, kind: Kind) -> R<()> {
        self.expire();
        let inner = self.lock();
        match inner.artifacts.get(id) {
            Some(a) if a.owner == owner && a.kind == kind => Ok(()),
            _ => Err(fail(404, GONE_TEXT)),
        }
    }

    /// Replaces what `owner` already holds of these kinds, as Node's `replacePrevious`.
    fn replace_previous(&self, owner: &str, kinds: &[Kind]) {
        self.expire();
        let gone: Vec<(String, Artifact)> = {
            let mut inner = self.lock();
            let ids: Vec<String> = inner
                .artifacts
                .iter()
                .filter(|(_, a)| a.owner == owner && kinds.contains(&a.kind) && !a.keep)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| inner.artifacts.remove(&id).map(|a| (id, a)))
                .collect()
        };
        for (id, artifact) in gone {
            self.discard(&id, &artifact);
        }
    }

    fn operate(self: &Arc<Self>) -> R<Operation> {
        let mut inner = self.lock();
        if inner.operating {
            return Err(fail(409, BUSY_TEXT));
        }
        inner.operating = true;
        Ok(Operation(self.clone()))
    }

    fn begin_upload(&self, owner: &str) -> R<()> {
        self.expire();
        {
            let inner = self.lock();
            if inner
                .artifacts
                .values()
                .any(|a| a.owner == owner && (a.in_use() || a.under_way()))
            {
                return Err(fail(
                    409,
                    "Another backup is being uploaded here. Wait for it to finish, then try again.",
                ));
            }
        }
        self.replace_previous(owner, &[Kind::Uploading, Kind::Upload, Kind::Staged]);
        if self.lock().artifacts.len() >= 4 {
            return Err(fail(
                409,
                "There are already four backup files in progress. Restart or wait an hour before uploading another.",
            ));
        }
        Ok(())
    }

    fn uploads_folder(&self) -> R<PathBuf> {
        let root = self.dir.join(".backups");
        let directory = root.join("uploads");
        for path in [&root, &directory] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
            if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
                return Err(fail(400, "Backup storage must not be a symbolic link."));
            }
        }
        Ok(directory)
    }
}

fn changed_failure() -> Failure {
    fail(403, "Your session changed. Reopen Backups and try again.")
}

struct Operation(Arc<Backups>);

impl Drop for Operation {
    fn drop(&mut self) {
        self.0.lock().operating = false;
    }
}

/// Ends an export whose client hung up before it was answered.
struct HangUp(Arc<AtomicBool>);

impl Drop for HangUp {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn serve(
    State(backups): State<Arc<Backups>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (owner, session) = match backups.authorize(&headers, &method) {
        Ok(who) => who,
        Err(refusal) => return *refusal,
    };
    let who = Who {
        method,
        headers,
        owner,
    };
    let mut response = match route(&backups, &uri, who, body).await {
        Ok(response) => response,
        Err(Failure(status, body)) => json_response(status, &body),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(session) = session {
        session.apply_renewal(&mut response);
    }
    response
        .extensions_mut()
        .insert(crate::protocol::NoSniffExempt);
    response
}

async fn route(b: &Arc<Backups>, uri: &Uri, who: Who, body: Body) -> R<Response> {
    let rest = uri.path().strip_prefix(PREFIX).unwrap_or("");
    let ok = |value: Value| Ok(json_response(StatusCode::OK, &value));
    let method = who.method.clone();
    match (&method, rest) {
        (&Method::GET, "status") => {
            let restored = b.restored["restored"] == true;
            ok(json!({
                "busy": b.maintenance.active(),
                "pendingRestore": b.maintenance.restored(),
                "reasons": b.maintenance.reasons(),
                "lastRestoreId": if restored { b.restored["id"].clone() } else { Value::Null },
                "safetyCopyPath": b.restored.get("safetyCopyPath").cloned().unwrap_or(Value::Null),
            }))
        }
        (&Method::POST, "client-state") => {
            let value = read_body(body, 1_000_000).await?;
            let id = uuid_field(object(&value)?, "restoreId")?;
            b.check(&who)?;
            if b.restored["restored"] != true || b.restored["id"] != id.as_str() {
                return Err(fail(
                    409,
                    "This restore has not completed. Restart OpenMausBot first.",
                ));
            }
            ok(
                json!({ "clientState": b.restored.get("clientState").cloned().unwrap_or_else(|| json!({})) }),
            )
        }
        (&Method::POST, "export") => export(b, &who, body).await,
        (&Method::POST, "upload") => upload(b, &who, body).await,
        (&Method::POST, "preview") => {
            let (id, password) = read_preview(body).await?;
            b.get(&id, &who.owner, Kind::Upload)?;
            let operation = b.operate()?;
            let staged = stage_preview(b, &who, id, password, operation).await?;
            Ok(json_response(StatusCode::OK, &staged))
        }
        (&Method::POST, "restore") => {
            let value = read_body(body, 1_000_000).await?;
            let map = object(&value)?;
            let id = uuid_field(map, "id");
            if map.get("confirmation") != Some(&json!("REPLACE")) {
                id?;
                return Err(fail(400, "Invalid input: expected \"REPLACE\""));
            }
            restore(b, &who, id?).await
        }
        (&Method::GET, _) if rest.starts_with("download/") => {
            download(b, &who.headers, &who.owner, &rest["download/".len()..]).await
        }
        (&Method::GET | &Method::POST, _) if rest.starts_with("export-jobs/") => {
            jobs::export(b, who, &rest["export-jobs/".len()..], body).await
        }
        (&Method::GET | &Method::POST, _) if rest.starts_with("preview-jobs/") => {
            jobs::preview(b, who, &rest["preview-jobs/".len()..], body).await
        }
        (&Method::GET | &Method::PUT | &Method::DELETE, _) if rest.starts_with("uploads/") => {
            jobs::upload(b, who, &rest["uploads/".len()..], uri, body).await
        }
        _ => Err(fail(404, "Unknown backup operation.")),
    }
}

struct ExportInput {
    password: String,
    client_state: Map<String, Value>,
}

async fn read_export(body: Body) -> R<ExportInput> {
    let value = read_body(body, MAX_CLIENT_STATE_BYTES + 8 * 1024).await?;
    let map = object(&value)?;
    let password = password(map)?;
    let state = match map.get("clientState") {
        None => Map::new(),
        Some(Value::Object(state)) => {
            if let Some(bad) = state.values().find(|v| !v.is_string()) {
                return Err(invalid("string", Some(bad)));
            }
            state.clone()
        }
        other => return Err(invalid("record", other)),
    };
    if serde_json::to_string(&state).map_or(0, |t| t.len()) > MAX_CLIENT_STATE_BYTES {
        return Err(fail(
            413,
            "Saved drafts exceed the 2 MB backup preference limit.",
        ));
    }
    let client_state: Map<String, Value> = state
        .into_iter()
        .filter(|(k, _)| CLIENT_KEYS.contains(&k.as_str()))
        .collect();
    Ok(ExportInput {
        password,
        client_state,
    })
}

async fn export(b: &Arc<Backups>, who: &Who, body: Body) -> R<Response> {
    let input = read_export(body).await?;
    let cancel = Arc::new(AtomicBool::new(false));
    let _hang_up = HangUp(cancel.clone());
    let operation = b.operate()?;
    let made = run_export(b, who, input, operation, false, cancel).await?;
    Ok(json_response(StatusCode::OK, &made))
}

async fn run_export(
    b: &Arc<Backups>,
    who: &Who,
    input: ExportInput,
    _operation: Operation,
    keep: bool,
    cancel: Arc<AtomicBool>,
) -> R<Value> {
    let limit = cancel.clone();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(EXPORT_MAX).await;
        limit.store(true, Ordering::Relaxed);
    });
    let made = {
        let exclusive = b.maintenance.take().await?;
        b.check(who)?;
        if keep {
            b.expire();
        } else {
            b.replace_previous(&who.owner, &[Kind::Download]);
        }
        if b.lock().artifacts.len() >= 4 {
            return Err(fail(
                409,
                "There are already four backup files in progress. Restart or wait an hour before creating another.",
            ));
        }
        let (dir, version, cancel) = (b.dir.clone(), b.app_version.clone(), cancel.clone());
        let made = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "data")]
            if let Some(release) = RELEASE_DATA.get() {
                release();
            }
            exclusive.lease().ensure_current()?;
            create_cancellable(
                &dir,
                &ExportOptions {
                    password: &input.password,
                    app_version: &version,
                    client_state: input.client_state,
                },
                &cancel,
            )
        })
        .await;
        stopper.abort();
        made.map_err(|_| {
            fail(
                400,
                "The backup worker stopped before completing. Try again.",
            )
        })??
    };
    let finish = (|| -> R<Value> {
        b.check(who)?;
        let bytes = std::fs::metadata(&made.path)?.len();
        let created = made.summary["createdAt"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let filename = format!(
            "OpenMausBot-{}.ombbackup",
            &created[..created.len().min(10)]
        );
        let mut artifact = Artifact::new(
            &who.owner,
            Kind::Download,
            Some(made.path.clone()),
            Some(made.summary.clone()),
        );
        artifact.keep = keep;
        b.lock().artifacts.insert(made.id.clone(), artifact);
        Ok(json!({ "id": made.id, "filename": filename, "bytes": bytes, "summary": made.summary }))
    })();
    if finish.is_err() {
        let _ = remove_job(&b.dir, &made.id);
    }
    finish
}

fn etag(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!(
        "\"{:x}-{:x}\"",
        meta.len(),
        meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
    )
}

async fn download(b: &Arc<Backups>, headers: &HeaderMap, owner: &str, id: &str) -> R<Response> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err(fail(404, "Unknown backup operation."));
    }
    b.get(id, owner, Kind::Download)?;
    let (path, created) = {
        let mut inner = b.lock();
        let artifact = inner
            .artifacts
            .get_mut(id)
            .ok_or_else(|| fail(404, GONE_TEXT))?;
        artifact.expires = artifact.expires.max(Instant::now() + EXPIRES);
        (
            artifact.path.clone().unwrap_or_default(),
            artifact
                .summary
                .as_ref()
                .and_then(|s| s["createdAt"].as_str())
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let meta = std::fs::metadata(&path)?;
    let size = meta.len();
    let tag = etag(&meta);
    let asked = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(from, to)| {
            let valid = !from.is_empty()
                && from.bytes().all(|c| c.is_ascii_digit())
                && to.bytes().all(|c| c.is_ascii_digit());
            valid.then(|| {
                (
                    from.parse::<u64>().ok(),
                    to.parse::<u64>().ok(),
                    to.is_empty(),
                )
            })
        });
    let fresh = headers
        .get("if-range")
        .is_none_or(|v| v.to_str().is_ok_and(|v| v == tag));
    let name = format!(
        "attachment; filename=\"OpenMausBot-{}.ombbackup\"",
        &created[..created.len().min(10)]
    );
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, name)
        .header("x-content-type-options", "nosniff")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &tag);
    let (status, start, end) = match asked.filter(|_| fresh) {
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
        Some((Some(start), end, open)) => {
            let end = if open {
                size.saturating_sub(1)
            } else {
                end.unwrap_or(u64::MAX).min(size.saturating_sub(1))
            };
            if start >= size || end < start {
                response = response
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .header(header::CONTENT_LENGTH, 0);
                return Ok(response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .body(Body::empty())
                    .expect("response"));
            }
            (StatusCode::PARTIAL_CONTENT, start, end)
        }
        Some(_) => {
            response = response
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .header(header::CONTENT_LENGTH, 0);
            return Ok(response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .body(Body::empty())
                .expect("response"));
        }
    };
    let length = if size == 0 { 0 } else { end - start + 1 };
    response = response.header(header::CONTENT_LENGTH, length);
    if status == StatusCode::PARTIAL_CONTENT {
        response = response.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    let mut file = tokio::fs::File::open(&path).await?;
    tokio::io::AsyncSeekExt::seek(&mut file, std::io::SeekFrom::Start(start)).await?;
    let held = (b.clone(), id.to_owned());
    let stream = futures_util::stream::unfold(
        (file, length, held, Instant::now()),
        |(mut file, left, held, last)| async move {
            if left == 0 {
                return None;
            }
            let mut chunk = vec![0u8; usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024)];
            let read = match file.read(&mut chunk).await {
                Ok(0) => return None,
                Ok(read) => read,
                Err(error) => return Some((Err(error), (file, 0, held, last))),
            };
            chunk.truncate(read);
            let mut last = last;
            if last.elapsed() >= Duration::from_secs(60) {
                if let Some(a) = held.0.lock().artifacts.get_mut(&held.1) {
                    a.expires = a.expires.max(Instant::now() + EXPIRES);
                }
                last = Instant::now();
            }
            Some((
                Ok(axum::body::Bytes::from(chunk)),
                (file, left - read as u64, held, last),
            ))
        },
    );
    Ok(response
        .status(status)
        .body(Body::from_stream(stream))
        .expect("response"))
}

/// Refuses an upload the disk has no room to keep and open, before a byte of it is kept.
fn room_for(directory: &Path, total: u64) -> R<()> {
    if free_bytes(directory).is_some_and(|free| free < total.saturating_mul(UPLOAD_ROOM_FACTOR)) {
        return Err(fail(413, NO_ROOM_TEXT));
    }
    Ok(())
}

async fn upload(b: &Arc<Backups>, who: &Who, body: Body) -> R<Response> {
    let _operation = b.operate()?;
    let length = who
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| (1..=MAX_UPLOAD_BYTES).contains(n))
        .ok_or_else(|| {
            fail(
                413,
                "Select a backup containing no more than 50 GB of workspace data.",
            )
        })?;
    b.begin_upload(&who.owner)?;
    let directory = b.uploads_folder()?;
    room_for(&directory, length)?;
    let id = uuid::Uuid::new_v4().to_string();
    let file = directory.join(format!("{id}.ombbackup"));
    let mut out = tokio::fs::File::from_std(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?,
    );
    let written = async {
        let mut bytes = 0u64;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|_| fail(400, "The upload was incomplete. Select the file again."))?;
            bytes += chunk.len() as u64;
            if bytes > MAX_UPLOAD_BYTES {
                return Err(fail(413, "The backup is too large."));
            }
            tokio::io::AsyncWriteExt::write_all(&mut out, &chunk).await?;
        }
        tokio::io::AsyncWriteExt::flush(&mut out).await?;
        if bytes != length {
            return Err(fail(
                400,
                "The upload was incomplete. Select the file again.",
            ));
        }
        b.check(who)
    }
    .await;
    if let Err(failure) = written {
        let _ = std::fs::remove_file(&file);
        return Err(failure);
    }
    let artifact = Artifact::new(&who.owner, Kind::Upload, Some(file), None);
    b.lock().artifacts.insert(id.clone(), artifact);
    Ok(json_response(StatusCode::OK, &json!({ "id": id })))
}

async fn read_preview(body: Body) -> R<(String, String)> {
    let value = read_body(body, 1_000_000).await?;
    let map = object(&value)?;
    Ok((uuid_field(map, "id")?, password(map)?))
}

/// An uploaded backup, opened and checked.
async fn stage_preview(
    b: &Arc<Backups>,
    who: &Who,
    id: String,
    password: String,
    operation: Operation,
) -> R<Value> {
    let (path, token) = {
        let mut inner = b.lock();
        let held = inner.artifacts.get_mut(&id);
        let artifact = held.ok_or_else(|| fail(404, GONE_TEXT))?;
        artifact.opening = true;
        (artifact.path.clone().unwrap_or_default(), artifact.token)
    };
    let (backups, upload) = (b.clone(), id.clone());
    let staged = tokio::task::spawn_blocking(move || {
        let staged = stage(&backups.dir, &path, &password, Some(&backups.app_version));
        drop(operation);
        backups.settle(&upload, token, &path);
        staged
    })
    .await
    .map_err(|_| {
        fail(
            400,
            "The backup worker stopped before completing. Try again.",
        )
    })?;
    let staged = match staged {
        Ok(staged) => staged,
        Err(error) => {
            let failure = Failure::from(error);
            if failure.1["error"] == NO_ROOM_TEXT {
                b.forget(&id, token);
            }
            return Err(failure);
        }
    };
    let still = b.check(who).and_then(|()| {
        if b.forget(&id, token) {
            Ok(())
        } else {
            Err(fail(404, GONE_TEXT))
        }
    });
    if let Err(failure) = still {
        let _ = remove_job(&b.dir, &staged.id);
        return Err(failure);
    }
    let summary = Some(staged.summary.clone());
    let artifact = Artifact::new(&who.owner, Kind::Staged, None, summary);
    b.lock().artifacts.insert(staged.id.clone(), artifact);
    Ok(json!({ "id": staged.id, "summary": staged.summary }))
}

async fn restore(b: &Arc<Backups>, who: &Who, id: String) -> R<Response> {
    b.get(&id, &who.owner, Kind::Staged)?;
    let operation = b.operate()?;
    let exclusive = b.maintenance.take().await?;
    b.check(who)?;
    let (backups, restoring) = (b.clone(), id.clone());
    // On a thread of its own: a client that hangs up must not open the workspace again once the restore is prepared.
    let mut result = tokio::task::spawn_blocking(move || {
        let _operation = operation;
        exclusive.lease().ensure_current()?;
        let result = commit_pending(&backups.dir, &restoring)?;
        exclusive.keep();
        backups.lock().artifacts.remove(&restoring);
        Ok::<_, BackupError>(result)
    })
    .await
    .map_err(|_| {
        fail(
            400,
            "The backup worker stopped before completing. Try again.",
        )
    })??;
    if let Some(map) = result.as_object_mut() {
        map.insert("restoreId".into(), json!(id));
    }
    Ok(json_response(StatusCode::OK, &result))
}
