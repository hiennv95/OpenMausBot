//! Backups the app asks after instead of waiting on one request: `export-jobs/<id>`, `preview-jobs/<id>`, and a file sent
//! in parts to `uploads/<id>`.

use super::*;
use tokio::sync::Notify;

const MAX_PART_BYTES: u64 = 32 * 1024 * 1024;
/// How long an upload in parts is kept after its last part while it is not whole.
const UPLOAD_IDLE: Duration = Duration::from_secs(15 * 60);
/// An upload that took a part this lately is still under way.
const UPLOAD_ACTIVE: Duration = Duration::from_secs(2 * 60);
const SESSION_CHECK: Duration = Duration::from_secs(30);
const NOT_HELD: &str = "This upload is no longer held. Select the file again.";
const STOPPED: &str = "The backup worker stopped before completing. Try again.";

/// How far an upload in parts has come.
pub(super) struct Part {
    received: u64,
    total: u64,
    active: Instant,
    pub(super) writing: bool,
    pub(super) stop: Arc<Notify>,
}

impl Artifact {
    pub(super) fn under_way(&self) -> bool {
        self.part
            .as_ref()
            .is_some_and(|part| part.active.elapsed() < UPLOAD_ACTIVE)
    }

    fn progress(&self, id: &str) -> Value {
        let (received, total) = self
            .part
            .as_ref()
            .map_or((0, 0), |part| (part.received, part.total));
        json!({"id": id, "received": received, "total": total, "complete": self.kind == Kind::Upload})
    }
}

pub(super) enum Export {
    Running,
    Ready {
        id: String,
        filename: String,
        expires: Instant,
    },
    Failed(Value),
}

fn failed(Failure(_, body): Failure) -> Value {
    let mut status = json!({"state": "failed"});
    if let (Some(status), Value::Object(body)) = (status.as_object_mut(), body) {
        status.extend(body);
    }
    status
}

fn job_id(raw: &str) -> R<String> {
    let named = !raw.is_empty()
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if !named {
        return Err(fail(404, "Unknown backup operation."));
    }
    if !valid_uuid(raw) {
        return Err(fail(400, "Invalid UUID"));
    }
    Ok(raw.to_ascii_lowercase())
}

fn accepted(asked: bool, body: &Value) -> Response {
    let status = if asked {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    json_response(status, body)
}

pub(super) async fn export(b: &Arc<Backups>, who: Who, raw: &str, body: Body) -> R<Response> {
    let id = job_id(raw)?;
    let input = if who.method == Method::POST {
        Some(read_export(body).await?)
    } else {
        None
    };
    b.check(&who)?;
    let key = format!("{}/{id}", who.owner);
    if let Some(status) = export_status(b, &key)? {
        return Ok(accepted(input.is_some(), &status));
    }
    let Some(input) = input else {
        return Err(fail(
            404,
            "This backup export is no longer available. Start another export.",
        ));
    };
    if b.maintenance.active() {
        return Err(fail(409, BUSY_TEXT));
    }
    let operation = b.operate()?;
    b.lock().exports.insert(key.clone(), Export::Running);
    let b = b.clone();
    tokio::spawn(async move {
        let cancel = Arc::new(AtomicBool::new(false));
        let watch = (who.owner != "local-owner").then(|| {
            let (b, who, cancel) = (b.clone(), who.clone(), cancel.clone());
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(SESSION_CHECK).await;
                    if b.check(&who).is_err() {
                        cancel.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            })
        });
        let made = run_export(&b, &who, input, operation, true, cancel).await;
        if let Some(watch) = watch {
            watch.abort();
        }
        let status = match made {
            Ok(made) => Export::Ready {
                id: made["id"].as_str().unwrap_or_default().to_owned(),
                filename: made["filename"].as_str().unwrap_or_default().to_owned(),
                expires: Instant::now() + EXPIRES,
            },
            Err(failure) => Export::Failed(failed(failure)),
        };
        b.lock().exports.insert(key.clone(), status);
        forget_export(&b, &key).await;
    });
    Ok(accepted(true, &json!({"state": "running"})))
}

fn export_status(b: &Backups, key: &str) -> R<Option<Value>> {
    let inner = b.lock();
    Ok(match inner.exports.get(key) {
        None => None,
        Some(Export::Running) => Some(json!({"state": "running"})),
        Some(Export::Failed(status)) => Some(status.clone()),
        Some(Export::Ready {
            id,
            filename,
            expires,
        }) => {
            let until = inner
                .artifacts
                .get(id)
                .map_or(*expires, |artifact| artifact.expires.max(*expires));
            let left = until.saturating_duration_since(Instant::now()).as_millis();
            if left == 0 {
                return Err(fail(404, "This backup has expired. Start another export."));
            }
            Some(
                json!({"state": "ready", "id": id, "filename": filename, "expiresInMs": left as u64}),
            )
        }
    })
}

/// A file still being downloaded, or downloaded lately, is kept, and so is its job.
async fn forget_export(b: &Backups, key: &str) {
    let mut wait = EXPIRES;
    loop {
        tokio::time::sleep(wait).await;
        let gone = {
            let mut inner = b.lock();
            let file = match inner.exports.get(key) {
                Some(Export::Ready { id, .. }) => Some(id.clone()),
                _ => None,
            };
            let held = file.as_ref().and_then(|id| inner.artifacts.get(id));
            if let Some(left) = held
                .and_then(|artifact| artifact.expires.checked_duration_since(Instant::now()))
                .filter(|left| !left.is_zero())
            {
                wait = left;
                continue;
            }
            inner.exports.remove(key);
            file.and_then(|id| inner.artifacts.remove(&id).map(|artifact| (id, artifact)))
        };
        if let Some((id, artifact)) = gone {
            b.discard(&id, &artifact);
        }
        break;
    }
}

pub(super) async fn preview(b: &Arc<Backups>, who: Who, raw: &str, body: Body) -> R<Response> {
    let key = format!("{}/{}", who.owner, job_id(raw)?);
    let input = if who.method == Method::POST {
        Some(read_preview(body).await?)
    } else {
        None
    };
    b.check(&who)?;
    let known = b.lock().previews.get(&key).cloned();
    if let Some(status) = known {
        return Ok(accepted(input.is_some(), &status));
    }
    let Some((id, password)) = input else {
        return Err(fail(
            404,
            "This backup check is no longer available. Validate the backup again.",
        ));
    };
    b.get(&id, &who.owner, Kind::Upload)?;
    let operation = b.operate()?;
    let running = json!({"state": "running"});
    b.lock().previews.insert(key.clone(), running.clone());
    let b = b.clone();
    tokio::spawn(async move {
        let status = match stage_preview(&b, &who, id, password, operation).await {
            Ok(mut staged) => {
                staged["state"] = json!("ready");
                staged
            }
            Err(failure) => failed(failure),
        };
        b.lock().previews.insert(key.clone(), status);
        tokio::time::sleep(EXPIRES).await;
        b.lock().previews.remove(&key);
    });
    Ok(accepted(true, &running))
}

/// `offset`, `total` and length of a part, as JavaScript's `Number` reads the first two.
fn part_of(uri: &Uri, headers: &HeaderMap) -> R<(u64, u64, u64)> {
    let whole = |number: f64| {
        (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number))
            .then_some(number as u64)
    };
    let query = |name: &str| {
        let text = uri.query().and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        });
        whole(text.map_or(0.0, |text| omb_backend::js_data::number(&text)))
    };
    let total = query("total")
        .filter(|total| (1..=MAX_UPLOAD_BYTES).contains(total))
        .ok_or_else(|| {
            fail(
                413,
                "Select a backup containing no more than 50 GB of workspace data.",
            )
        })?;
    let offset = query("offset")
        .filter(|offset| *offset < total)
        .ok_or_else(|| fail(400, "Invalid backup upload."))?;
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|length| (1..=MAX_PART_BYTES).contains(length) && offset + length <= total)
        .ok_or_else(|| fail(413, "Invalid backup upload."))?;
    Ok((offset, total, length))
}

pub(super) async fn upload(
    b: &Arc<Backups>,
    who: Who,
    raw: &str,
    uri: &Uri,
    body: Body,
) -> R<Response> {
    let id = job_id(raw)?;
    b.expire();
    let mine = |artifact: &Artifact| {
        artifact.owner == who.owner && matches!(artifact.kind, Kind::Upload | Kind::Uploading)
    };
    if who.method == Method::GET {
        let inner = b.lock();
        let held = inner.artifacts.get(&id).filter(|held| mine(held));
        let held = held.ok_or_else(|| fail(404, NOT_HELD))?;
        return Ok(json_response(StatusCode::OK, &held.progress(&id)));
    }
    if who.method == Method::DELETE {
        let gone = {
            let mut inner = b.lock();
            let held = inner.artifacts.get(&id).is_some_and(&mine);
            held.then(|| inner.artifacts.remove(&id)).flatten()
        };
        if let Some(artifact) = gone {
            b.discard(&id, &artifact);
        }
        return Ok(json_response(StatusCode::OK, &json!({"id": id})));
    }
    let (offset, total, length) = part_of(uri, &who.headers)?;
    let (known, another) = {
        let inner = b.lock();
        let held = inner.artifacts.get(&id);
        (held.is_some_and(&mine), held.is_some())
    };
    if !known {
        if offset != 0 || another {
            return Err(fail(404, NOT_HELD));
        }
        b.begin_upload(&who.owner)?;
        let directory = b.uploads_folder()?;
        let file = directory.join(format!("{id}.ombbackup"));
        room_for(&directory, total)?;
        let _ = std::fs::remove_file(&file);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        let mut artifact = Artifact::new(&who.owner, Kind::Uploading, Some(file), None);
        artifact.expires = Instant::now() + UPLOAD_IDLE;
        artifact.part = Some(Part {
            received: 0,
            total,
            active: Instant::now(),
            writing: false,
            stop: Arc::default(),
        });
        b.lock().artifacts.insert(id.clone(), artifact);
    }
    let (path, token, stop) = {
        let mut inner = b.lock();
        let held = inner
            .artifacts
            .get_mut(&id)
            .ok_or_else(|| fail(404, NOT_HELD))?;
        let progress = held.progress(&id);
        let whole = held.kind == Kind::Upload;
        let (path, token) = (held.path.clone().unwrap_or_default(), held.token);
        match &mut held.part {
            Some(part)
                if !whole && !part.writing && part.total == total && part.received == offset =>
            {
                part.writing = true;
                (path, token, part.stop.clone())
            }
            part => {
                let same = part.as_ref().is_some_and(|part| part.total == total);
                let mut answer = progress;
                if !whole {
                    answer["error"] = json!("This part of the upload was not the next one.");
                }
                let status = if whole && same {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                };
                return Ok(json_response(status, &answer));
            }
        }
    };
    let writing = Writing {
        b: b.clone(),
        id: id.clone(),
        path: path.clone(),
        token,
    };
    let written = tokio::select! {
        written = write_part(&path, offset, length, body) => written,
        () = stop.notified() => Err(Broken::Ended(fail(400, STOPPED))),
    };
    let result = match written {
        Ok(()) => b.check(&who).map_err(Broken::Ended),
        Err(broken) => Err(broken),
    };
    let answer = {
        let mut inner = b.lock();
        let held = inner
            .artifacts
            .get_mut(&id)
            .filter(|held| held.token == token);
        match (held, result) {
            (_, Err(Broken::Cut(failure))) => Err(failure),
            (held, Err(Broken::Ended(failure))) => {
                if held.is_some() {
                    inner.artifacts.remove(&id);
                }
                Err(failure)
            }
            (None, Ok(())) => Err(fail(404, NOT_HELD)),
            (Some(held), Ok(())) => {
                let part = held.part.as_mut().expect("an upload in parts");
                part.received = offset + length;
                part.active = Instant::now();
                let whole = part.received == total;
                held.expires = Instant::now() + if whole { EXPIRES } else { UPLOAD_IDLE };
                if whole {
                    held.kind = Kind::Upload;
                }
                Ok(held.progress(&id))
            }
        }
    };
    drop(writing);
    Ok(json_response(StatusCode::OK, &answer?))
}

/// The writing of a part, over when this is dropped, as also when its client hangs up.
struct Writing {
    b: Arc<Backups>,
    id: String,
    path: PathBuf,
    token: uuid::Uuid,
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.b.settle(&self.id, self.token, &self.path);
    }
}

enum Broken {
    /// The part only stopped arriving: what came is written over by its next try.
    Cut(Failure),
    /// Sending it again cures nothing, so nothing of the upload is kept.
    Ended(Failure),
}

async fn write_part(path: &Path, offset: u64, length: u64, body: Body) -> Result<(), Broken> {
    let disk = |error: std::io::Error| Broken::Ended(error.into());
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(disk)?;
    tokio::io::AsyncSeekExt::seek(&mut out, std::io::SeekFrom::Start(offset))
        .await
        .map_err(disk)?;
    let cut = || Broken::Cut(fail(400, "The upload was incomplete. Try again."));
    let mut bytes = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| cut())?;
        bytes += chunk.len() as u64;
        if bytes > length {
            return Err(Broken::Ended(fail(
                413,
                "The upload was larger than it said.",
            )));
        }
        tokio::io::AsyncWriteExt::write_all(&mut out, &chunk)
            .await
            .map_err(disk)?;
    }
    tokio::io::AsyncWriteExt::flush(&mut out)
        .await
        .map_err(disk)?;
    if bytes == length { Ok(()) } else { Err(cut()) }
}
