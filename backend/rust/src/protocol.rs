use crate::botmrr::{self, PreviewError as BotMrrError};
use crate::community_catalog::Catalog;
use crate::desktop::{Desktop, Refusal};
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path as RoutePath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::sync::{Semaphore, SemaphorePermit};

const APP: &str = "openmausbot";
const STATIC_INLINE_BYTES: usize = 64 * 1024;
const STATIC_CHUNK_BYTES: usize = 256 * 1024;
static BOTMRR_REQUEST: Semaphore = Semaphore::const_new(1);

struct BotMrrBody(Vec<u8>, SemaphorePermit<'static>);

impl AsRef<[u8]> for BotMrrBody {
    fn as_ref(&self) -> &[u8] {
        let Self(bytes, _permit) = self;
        bytes
    }
}

pub(super) struct AppState {
    desktop: Option<Arc<Desktop>>,
    community_catalog: Option<Catalog>,
    static_ready: bool,
    static_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[cfg(unix)]
    pub(super) standalone: Option<Arc<crate::standalone_sessions::StandaloneAuth>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Health {
    Public {
        app: &'static str,
    },
    Desktop {
        app: &'static str,
        pid: u32,
        #[serde(rename = "static")]
        static_ready: bool,
    },
}

async fn health(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return method_not_allowed();
    }
    let body = if state
        .desktop
        .as_ref()
        .is_some_and(|desktop| desktop.authorize_read(&headers).is_ok())
    {
        Health::Desktop {
            app: APP,
            pid: std::process::id(),
            static_ready: state.static_ready,
        }
    } else {
        Health::Public { app: APP }
    };
    Json(body).into_response()
}

async fn session(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return method_not_allowed();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    #[cfg(unix)]
    if let Some(auth) = state.standalone.as_ref()
        && let Some(response) = crate::standalone_sessions::session_identity(auth, &headers)
    {
        return response;
    }
    match desktop.authorize_read(&headers) {
        Ok(environment_id) => {
            let body = json!({
                "kind": "loopback", "scopes": ["admin", "client"], "environmentId": environment_id,
            });
            #[cfg(unix)]
            let body = {
                let mut body = body;
                if state
                    .standalone
                    .as_ref()
                    .is_some_and(|auth| auth.has_other_people())
                {
                    body["speaker"] = json!("loopback");
                }
                body
            };
            Json(body).into_response()
        }
        Err(refusal) => refusal_response(refusal),
    }
}

async fn edition(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return method_not_allowed();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match desktop.authorize_read(&headers) {
        Ok(_) => Json(json!({ "edition": "oss", "features": [] })).into_response(),
        Err(refusal) => refusal_response(refusal),
    }
}

async fn stop_line(State(state): State<Arc<AppState>>, request: Request) -> Response {
    if request.method() != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = desktop.authorize_read(request.headers()) {
        return refusal_response(refusal);
    }
    let body = match to_bytes(request.into_body(), 8_192).await {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "expected a small JSON body" })),
            )
                .into_response();
        }
    };
    let parsed: Value = match if body.is_empty() {
        Ok(Value::Object(Default::default()))
    } else {
        omb_backend::json_input::from_slice(&body)
    } {
        Ok(parsed) => parsed,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "expected a small JSON body" })),
            )
                .into_response();
        }
    };
    let Some(text) = parsed.get("text").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "text must be a string" })),
        )
            .into_response();
    };
    let stop = text.encode_utf16().count() <= 2_000 && crate::stop_line::is_stop_command(text);
    Json(json!({ "stop": stop })).into_response()
}

async fn time_zone(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = desktop.authorize_read(&headers) {
        return refusal_response(refusal);
    }
    match method {
        Method::GET => Json(json!({
            "timeZone": crate::time_zone::current_time_zone(),
            "adopts": false,
        }))
        .into_response(),
        Method::PUT => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "This computer tells time in its own time zone." })),
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn seats(State(state): State<Arc<AppState>>, method: Method, headers: HeaderMap) -> Response {
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = desktop.authorize_read(&headers) {
        return refusal_response(refusal);
    }
    if method != Method::GET {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({ "seats": crate::seats::seat_count(&[], &[], &[]) })).into_response()
}

pub(super) const BANNER_RECORD: &str = "workspace-banner.json";

#[derive(Serialize)]
pub(super) struct StoredBanner {
    name: String,
    width: u32,
    height: u32,
}

fn banner_version(name: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    let digest = sha2::Sha256::digest(name.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)[..16].to_owned()
}

fn banner_name_valid(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(extension, "png" | "jpg" | "webp")
        && !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn banner_side(value: &Value) -> Option<u32> {
    let side = value.as_f64()?;
    ((1.0..=1600.0).contains(&side) && side.fract() == 0.0).then_some(side as u32)
}

fn read_banner_record(data_dir: &Path) -> Option<StoredBanner> {
    parse_banner_record(&std::fs::read(data_dir.join(BANNER_RECORD)).ok()?)
}

pub(super) fn parse_banner_record(bytes: &[u8]) -> Option<StoredBanner> {
    let raw: Value = serde_json::from_slice(bytes).ok()?;
    let name = raw["name"]
        .as_str()
        .filter(|name| banner_name_valid(name))?;
    Some(StoredBanner {
        name: name.to_owned(),
        width: banner_side(&raw["width"])?,
        height: banner_side(&raw["height"])?,
    })
}

pub(super) fn banner_summary(banner: &StoredBanner) -> Value {
    json!({
        "version": banner_version(&banner.name),
        "width": banner.width,
        "height": banner.height,
    })
}

fn stage_banner_file(directory: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn sync_banner_directory(directory: &Path) -> io::Result<()> {
    if cfg!(unix) {
        std::fs::File::open(directory)?.sync_all()?;
    }
    Ok(())
}

fn save_banner(
    data_dir: &Path,
    attachments: &Path,
    checked: crate::banner_check::CheckedBanner,
) -> io::Result<StoredBanner> {
    let extension = match checked.mime {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    };
    let banner = StoredBanner {
        name: format!("{}.{extension}", uuid::Uuid::new_v4()),
        width: checked.width,
        height: checked.height,
    };
    std::fs::create_dir_all(attachments)?;
    let before = read_banner_record(data_dir);
    let path = attachments.join(&banner.name);
    stage_banner_file(attachments, &checked.bytes)?.persist_noclobber(&path)?;
    let publish = || -> io::Result<()> {
        sync_banner_directory(attachments)?;
        stage_banner_file(data_dir, &serde_json::to_vec(&banner)?)?
            .persist(data_dir.join(BANNER_RECORD))?;
        Ok(())
    };
    if let Err(error) = publish() {
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    sync_banner_directory(data_dir)?;
    if let Some(before) = before {
        let _ = std::fs::remove_file(attachments.join(before.name));
    }
    Ok(banner)
}

fn clear_banner(data_dir: &Path, attachments: &Path) -> io::Result<()> {
    let before = read_banner_record(data_dir);
    match std::fs::remove_file(data_dir.join(BANNER_RECORD)) {
        Ok(()) => sync_banner_directory(data_dir)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    if let Some(before) = before {
        let _ = std::fs::remove_file(attachments.join(before.name));
    }
    Ok(())
}

fn banner_write_failed() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": "The banner could not be saved" })),
    )
        .into_response()
}

fn banner_refusal(error: crate::banner_check::BannerRefusal) -> Response {
    use crate::banner_check::BannerRefusal as Refusal;
    let (status, key, message) = match error {
        Refusal::Format => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "format",
            "Use a PNG, JPEG or WebP picture.",
        ),
        Refusal::Size => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "size",
            "Use a picture of 400 KB or less.",
        ),
        Refusal::Dimensions => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "dimensions",
            "Use a picture of at most 1600 pixels across.",
        ),
        Refusal::Animated => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "animated",
            "Use a still picture.",
        ),
        Refusal::Damaged => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "damaged",
            "That picture couldn't be read. Try another one.",
        ),
    };
    (status, Json(json!({ "error": message, "refusal": key }))).into_response()
}

async fn workspace_banner(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let authorization = match *request.method() {
        Method::GET | Method::HEAD | Method::OPTIONS => {
            desktop.authorize_read(request.headers()).map(drop)
        }
        _ => desktop.authorize_write(request.headers()),
    };
    if let Err(refusal) = authorization {
        return refusal_response(refusal);
    }
    let Some(data_dir) = state.data_dir.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let attachments = data_dir.join("attachments");
    match *request.method() {
        Method::GET => {
            let Some(banner) = read_banner_record(&data_dir) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "This workspace has no banner picture." })),
                )
                    .into_response();
            };
            let Ok(bytes) = std::fs::read(attachments.join(&banner.name)) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "This workspace has no banner picture." })),
                )
                    .into_response();
            };
            let mime = match banner.name.rsplit('.').next() {
                Some("png") => "image/png",
                Some("webp") => "image/webp",
                _ => "image/jpeg",
            };
            let etag = format!("\"{}\"", banner_version(&banner.name));
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-cache"),
            );
            headers.insert(
                header::ETAG,
                HeaderValue::from_str(&etag).expect("etag is header-safe"),
            );
            headers.insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'"),
            );
            if request
                .headers()
                .get(header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                == Some(etag.as_str())
            {
                return (StatusCode::NOT_MODIFIED, headers).into_response();
            }
            headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&bytes.len().to_string()).expect("length is header-safe"),
            );
            (headers, bytes).into_response()
        }
        Method::PUT => {
            let declared = request
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok());
            if declared.is_some_and(|length| length > crate::banner_check::MAX_BYTES) {
                return banner_refusal(crate::banner_check::BannerRefusal::Size);
            }
            let body = match to_bytes(request.into_body(), crate::banner_check::MAX_BYTES + 1).await
            {
                Ok(body) if body.len() <= crate::banner_check::MAX_BYTES => body,
                _ => return banner_refusal(crate::banner_check::BannerRefusal::Size),
            };
            let checked = match crate::banner_check::check_banner(&body) {
                Ok(checked) => checked,
                Err(refusal) => return banner_refusal(refusal),
            };
            match save_banner(&data_dir, &attachments, checked) {
                Ok(banner) => Json(json!({ "banner": banner_summary(&banner) })).into_response(),
                Err(_) => banner_write_failed(),
            }
        }
        Method::DELETE => {
            if clear_banner(&data_dir, &attachments).is_err() {
                return banner_write_failed();
            }
            Json(json!({ "banner": null })).into_response()
        }
        _ => (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({ "error": "Use GET, PUT or DELETE." })),
        )
            .into_response(),
    }
}

async fn environment(State(state): State<Arc<AppState>>, method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let label = crate::environment::label_for(
        std::env::var("OMB_ENVIRONMENT_LABEL").ok().as_deref(),
        std::env::var("OMB_SERVER_NAME").ok().as_deref(),
        &crate::environment::hostname(),
    );
    Json(crate::environment::desktop_descriptor(
        desktop.environment_id(),
        label,
        crate::environment::platform_name(std::env::consts::OS),
        crate::environment::version_for(std::env::var("OMB_APP_VERSION").ok().as_deref()),
    ))
    .into_response()
}

async fn team_catalog(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return method_not_allowed();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = desktop.authorize_read(&headers) {
        return refusal_response(refusal);
    }
    match &state.community_catalog {
        Some(catalog) => {
            ([(header::CONTENT_TYPE, "application/json")], catalog.body()).into_response()
        }
        None => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "The team library is unavailable" })),
        )
            .into_response(),
    }
}

#[cfg(unix)]
async fn team_preview(
    State(state): State<Arc<AppState>>,
    RoutePath(slug): RoutePath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    use crate::community_catalog::PreviewError;

    if method != Method::GET {
        return method_not_allowed();
    }
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(refusal) = desktop.authorize_read(&headers) {
        return refusal_response(refusal);
    }
    let result = if let Some(catalog) = &state.community_catalog {
        catalog.preview(&slug).await
    } else {
        Err(PreviewError::Unavailable)
    };
    let (status, message) = match result {
        Ok(team) => return ([(header::CONTENT_TYPE, "application/json")], team).into_response(),
        Err(PreviewError::UnknownTeam) => {
            (StatusCode::NOT_FOUND, "That library team was not found")
        }
        Err(PreviewError::Unavailable) => (StatusCode::BAD_GATEWAY, "The team could not be loaded"),
        Err(PreviewError::Busy) => (StatusCode::SERVICE_UNAVAILABLE, "The team library is busy"),
    };
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) fn refusal_response(refusal: Refusal) -> Response {
    let (status, key, error) = refusal.wire();
    let mut body = json!({ "error": error, "errorKey": format!("serverError.auth.{key}") });
    if matches!(refusal, Refusal::UnknownSession) {
        body["code"] = json!("session_unknown");
    }
    (status, Json(body)).into_response()
}

async fn botmrr_preview(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let Some(desktop) = &state.desktop else {
        return StatusCode::NOT_FOUND.into_response();
    };
    preview_template(desktop, request).await
}

pub(super) fn is_template_preview(request: &Request) -> bool {
    request.uri().query().and_then(|query| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("preview="))
    }) == Some("1")
}

pub(super) async fn preview_template(desktop: &Desktop, request: Request) -> Response {
    preview_template_from(desktop, request, |body| {
        botmrr::preview(body).map_err(|error| Box::new(template_refusal(error)))
    })
    .await
}

pub(super) async fn preview_template_from(
    desktop: &Desktop,
    request: Request,
    preview: impl FnOnce(&[u8]) -> Result<Value, Box<Response>> + Send + 'static,
) -> Response {
    if let Err(refusal) = desktop.authorize_read(request.headers()) {
        return refusal_response(refusal);
    }
    if !is_template_preview(&request) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (body, slot) = match template_body(request).await {
        Ok(content) => content,
        Err(response) => return *response,
    };
    let result = tokio::task::spawn_blocking(move || {
        let details = preview(&body)?;
        let bytes = serde_json::to_vec(&details)
            .map_err(|_| Box::new(template_refusal(BotMrrError::Invalid)))?;
        Ok::<_, Box<Response>>(Bytes::from_owner(BotMrrBody(bytes, slot)))
    })
    .await;
    match result {
        Ok(Ok(body)) => ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
        Ok(Err(error)) => *error,
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Template preview failed" })),
        )
            .into_response(),
    }
}

pub(super) async fn template_body(
    request: Request,
) -> Result<(Bytes, SemaphorePermit<'static>), Box<Response>> {
    let Ok(slot) = BOTMRR_REQUEST.try_acquire() else {
        return Err(Box::new(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "Template processing is busy" })),
            )
                .into_response(),
        ));
    };
    match tokio::time::timeout(
        Duration::from_secs(15),
        to_bytes(request.into_body(), botmrr::BODY_LIMIT),
    )
    .await
    {
        Ok(Ok(body)) => Ok((body, slot)),
        Ok(Err(_)) => Err(Box::new(StatusCode::PAYLOAD_TOO_LARGE.into_response())),
        Err(_) => Err(Box::new(StatusCode::REQUEST_TIMEOUT.into_response())),
    }
}

pub(super) fn template_refusal(error: BotMrrError) -> Response {
    let (status, message) = match error {
        BotMrrError::Invalid => (
            StatusCode::BAD_REQUEST,
            "This folder could not be read as a BotMRR v2 template",
        ),
        BotMrrError::Refused(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response();
        }
        BotMrrError::TooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "This folder is larger than allowed",
        ),
        #[cfg(unix)]
        BotMrrError::Unsupported => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "This template uses features the Rust backend cannot install yet",
        ),
    };
    (status, Json(json!({ "error": message }))).into_response()
}

fn mime_for(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("txt") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn entry_file(path: &str) -> &str {
    match path {
        "/" => "/index.html",
        "/rail" => "/rail.html",
        "/point" => "/point.html",
        _ => path,
    }
}

fn resolve_inside(root: &Path, target: &str) -> Option<PathBuf> {
    let full = root.join(target.replace("..", "").trim_start_matches('/'));
    let resolved = full.canonicalize().ok()?;
    resolved.starts_with(root).then_some(resolved)
}

fn etag_for(size: u64, mtime_ms: u64) -> String {
    format!("W/\"{size:x}-{mtime_ms:x}\"")
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    let Some(sent) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let sent = sent.trim();
    if sent == "*" {
        return true;
    }
    sent.split(',').any(|part| part.trim() == etag)
}

fn serve_headers(mime: &str, path: &str, headers: &mut HeaderMap) {
    if mime == "text/html" {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    } else if path.starts_with("/assets/") {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
}

fn send_file(path: &str, file: &Path, if_none_match: &HeaderMap) -> Option<Response> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mtime_ms = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|age| age.as_millis() as u64)?;
    let size = metadata.len();
    let etag = etag_for(size, mtime_ms);
    let mime = mime_for(file.to_str()?);
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("etag is header-safe"),
    );
    serve_headers(mime, path, &mut headers);
    if etag_matches(if_none_match, &etag) {
        return Some((StatusCode::NOT_MODIFIED, headers).into_response());
    }
    let mut file = std::fs::File::open(file).ok()?;
    let body = if size <= STATIC_INLINE_BYTES as u64 {
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes).ok()?;
        Body::from(bytes)
    } else {
        let mut file = tokio::fs::File::from_std(file);
        file.set_max_buf_size(STATIC_CHUNK_BYTES);
        Body::from_stream(stream::try_unfold(
            (file, size),
            |(mut file, left)| async move {
                if left == 0 {
                    return Ok::<_, io::Error>(None);
                }
                let mut bytes = vec![0; left.min(STATIC_CHUNK_BYTES as u64) as usize];
                file.read_exact(&mut bytes).await?;
                let left = left - bytes.len() as u64;
                Ok(Some((bytes, (file, left))))
            },
        ))
    };
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&size.to_string()).expect("length is header-safe"),
    );
    Some((headers, body).into_response())
}

async fn static_file(
    State(state): State<Arc<AppState>>,
    RoutePath(path): RoutePath<String>,
    headers: HeaderMap,
) -> Response {
    let Some(root) = state.static_dir.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let request_path = format!("/{path}");
    if request_path.starts_with("/api/") || request_path.starts_with("/.well-known/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let safe = entry_file(&request_path);
    if let Some(file) = resolve_inside(root, safe)
        && let Some(response) = send_file(safe, &file, &headers)
    {
        return response;
    }
    resolve_inside(root, "/index.html")
        .and_then(|fallback| send_file("/index.html", &fallback, &headers))
        .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

fn method_not_allowed() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response()
}

pub(super) fn router(
    desktop: Option<Arc<Desktop>>,
    static_dir: Option<PathBuf>,
    community_catalog: Option<&Path>,
    workspace_installs: bool,
) -> io::Result<Router> {
    router_with_data_dir(
        desktop,
        static_dir,
        community_catalog,
        workspace_installs,
        std::env::var_os("OMB_DATA_DIR").map(PathBuf::from),
    )
}

fn router_with_data_dir(
    desktop: Option<Arc<Desktop>>,
    static_dir: Option<PathBuf>,
    community_catalog: Option<&Path>,
    workspace_installs: bool,
    data_dir: Option<PathBuf>,
) -> io::Result<Router> {
    let static_ui = static_dir.and_then(|dir| {
        let root = std::fs::canonicalize(&dir).ok()?;
        let index = resolve_inside(&root, "/index.html")?;
        if !std::fs::metadata(&index).ok()?.is_file() {
            return None;
        }
        Some(root)
    });
    #[cfg(unix)]
    let standalone = desktop
        .clone()
        .zip(data_dir.clone())
        .map(|(desktop, dir)| crate::standalone_sessions::StandaloneAuth::open(desktop, &dir))
        .transpose()?
        .map(Arc::new);
    #[cfg(unix)]
    if let (Some(desktop), Some(authority)) = (&desktop, &standalone) {
        desktop.bind_sessions(authority)?;
    }
    let state = Arc::new(AppState {
        desktop,
        community_catalog: community_catalog.and_then(|path| match Catalog::open(path) {
            Ok(catalog) => Some(catalog),
            Err(error) => {
                eprintln!("community catalog unavailable: {error}");
                None
            }
        }),
        static_ready: static_ui.is_some(),
        static_dir: static_ui,
        data_dir,
        #[cfg(unix)]
        standalone,
    });
    #[cfg(unix)]
    use crate::standalone_sessions as sessions;
    let router = Router::new()
        .route("/.well-known/openmausbot/environment", any(environment))
        .route("/api/health", any(health))
        .route("/api/auth/session", any(session))
        .route("/api/edition", any(edition))
        .route("/api/stop-line", any(stop_line))
        .route("/api/time-zone", any(time_zone))
        .route("/api/seats", any(seats))
        .route("/api/team-library/catalog", any(team_catalog))
        .route("/api/workspace/banner", any(workspace_banner));
    let router = if workspace_installs {
        router
    } else {
        router.route("/api/share/import", post(botmrr_preview))
    };
    #[cfg(unix)]
    let router = router.route("/api/team-library/teams/{slug}", any(team_preview));
    #[cfg(unix)]
    let router = if state.standalone.is_some() {
        router
            .route(
                "/api/auth/stream-ticket",
                post(sessions::issue_stream_ticket),
            )
            .route("/api/auth/logout", post(sessions::logout))
            .route("/api/auth/pairing", any(sessions::pairing_collection))
            .route("/api/auth/pairing/{id}", any(sessions::cancel_pairing))
            .route("/api/auth/pair", any(sessions::exchange_pair))
            .route("/api/pair", any(sessions::exchange_legacy))
            .route("/api/auth/sessions", any(sessions::list_sessions))
            .route("/api/auth/sessions/{id}", any(sessions::revoke_session))
    } else {
        router
    };
    let mut router = router.with_state(Arc::clone(&state));
    if state.static_dir.is_some() {
        router = router.merge(
            Router::new()
                .route("/", get(static_root))
                .route("/{*path}", get(static_file))
                .with_state(state),
        );
    }
    Ok(router)
}

/// What of an answered request's body is still read: more than any part a client sends whole (32 MiB).
const UNREAD_MAX: usize = 40 * 1024 * 1024;
const UNREAD_WAIT: Duration = Duration::from_secs(30);

/// Reads on to the end of a body its route answered without reading, before the answer goes out. hyper closes such a connection,
/// and a client still sending then sees a broken pipe instead of the answer; Node reads on.
pub(crate) async fn read_on(request: Request, next: axum::middleware::Next) -> Response {
    let large = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|length| (64 * 1024..=UNREAD_MAX).contains(&length));
    if !large {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let shared = Arc::new(std::sync::Mutex::new(body.into_data_stream()));
    let lent = shared.clone();
    let mut rest = stream::poll_fn(move |context| {
        shared
            .lock()
            .expect("request body")
            .poll_next_unpin(context)
    });
    let body = Body::from_stream(stream::poll_fn(move |context| {
        lent.lock().expect("request body").poll_next_unpin(context)
    }));
    let response = next.run(Request::from_parts(parts, body)).await;
    let _ = tokio::time::timeout(UNREAD_WAIT, async {
        while let Some(Ok(_)) = rest.next().await {}
    })
    .await;
    response
}

/// API JSON is per-session data: caches must not keep it and browsers must not guess its type.
pub(crate) async fn private_json(request: Request, next: axum::middleware::Next) -> Response {
    let path = request.uri().path();
    let api = path.starts_with("/api/") || path.starts_with("/.well-known/");
    let mut response = next.run(request).await;
    let exempt = response.extensions().get::<NoSniffExempt>().is_some();
    let headers = response.headers_mut();
    if api
        && headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|mime| mime == "application/json")
    {
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
        if !exempt {
            headers
                .entry("x-content-type-options")
                .or_insert(HeaderValue::from_static("nosniff"));
        }
    }
    response
}

/// Pinned Node's own answers of `/api/workspace-backup/*` carry no `x-content-type-options`; the gate's refusals do.
#[derive(Clone, Copy)]
pub(super) struct NoSniffExempt;

async fn static_root(state: State<Arc<AppState>>, headers: HeaderMap) -> Response {
    static_file(state, RoutePath(String::new()), headers).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(dir: &Path) -> Arc<AppState> {
        Arc::new(AppState {
            desktop: None,
            community_catalog: None,
            static_ready: true,
            static_dir: Some(dir.to_owned()),
            data_dir: None,
            #[cfg(unix)]
            standalone: None,
        })
    }

    async fn get(state: &Arc<AppState>, path: &str, headers: HeaderMap) -> Response {
        static_file(
            State(Arc::clone(state)),
            RoutePath(path.to_owned()),
            headers,
        )
        .await
    }

    fn fixture_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("fixture dir");
        std::fs::create_dir_all(dir.path().join("assets")).expect("assets dir");
        std::fs::write(
            dir.path().join("index.html"),
            "<html><script src='/assets/readiness.js'></script></html>",
        )
        .expect("index");
        std::fs::write(
            dir.path().join("assets/readiness.js"),
            "globalThis.readinessFixture = true;",
        )
        .expect("asset");
        std::fs::write(dir.path().join("rail.html"), "<html>rail</html>").expect("rail");
        std::fs::write(dir.path().join("notes.txt"), "plain notes").expect("text");
        dir
    }

    #[tokio::test]
    async fn only_api_json_is_private_and_untyped_guesses_are_refused() {
        use tower::ServiceExt;
        let app = Router::new()
            .route(
                "/api/data",
                axum::routing::get(|| async { Json(serde_json::json!({})) }),
            )
            .route("/api/text", axum::routing::get(|| async { "text" }))
            .route(
                "/api/kept",
                axum::routing::get(|| async {
                    ([(header::CACHE_CONTROL, "max-age=60")], Json(()))
                }),
            )
            .route(
                "/data.json",
                axum::routing::get(|| async { Json(serde_json::json!({})) }),
            )
            .layer(axum::middleware::from_fn(private_json));
        for (path, cache, sniff) in [
            ("/api/data", Some("no-store"), Some("nosniff")),
            ("/api/kept", Some("max-age=60"), Some("nosniff")),
            ("/api/text", None, None),
            ("/data.json", None, None),
        ] {
            let request = Request::get(path).body(axum::body::Body::empty()).unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap());
            assert_eq!(header("cache-control"), cache, "{path}");
            assert_eq!(header("x-content-type-options"), sniff, "{path}");
        }
    }

    #[tokio::test]
    async fn large_static_body_yields_bounded_chunks() {
        use futures_util::StreamExt;

        let dir = fixture_dir();
        let state = state(&std::fs::canonicalize(dir.path()).expect("canonical root"));
        let data = vec![b'a'; STATIC_CHUNK_BYTES * 2 + 1];
        std::fs::write(dir.path().join("large.bin"), &data).expect("large asset");

        let response = get(&state, "large.bin", HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let mut offset = 0;
        while let Some(frame) = body.next().await {
            let frame = frame.expect("asset frame");
            assert!(!frame.is_empty());
            assert!(frame.len() <= STATIC_CHUNK_BYTES);
            assert_eq!(&frame[..], &data[offset..offset + frame.len()]);
            offset += frame.len();
        }
        assert_eq!(offset, data.len());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fallback_stays_inside_the_static_root_after_index_replacement() {
        let outside = tempfile::NamedTempFile::new().expect("outside fixture");
        let dir = fixture_dir();
        let state = state(&std::fs::canonicalize(dir.path()).expect("canonical root"));
        std::fs::remove_file(dir.path().join("index.html")).expect("replace index");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("index.html"))
            .expect("alternate fixture index");

        let response = get(&state, "settings/advanced", HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn static_responses_carry_the_upstream_cache_headers() {
        let dir = fixture_dir();
        let state = state(&std::fs::canonicalize(dir.path()).expect("canonical root"));

        let page = get(&state, "", HeaderMap::new()).await;
        assert_eq!(page.status(), StatusCode::OK);
        let headers = page.headers();
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "frame-ancestors 'none'"
        );
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        assert_eq!(headers[header::CONTENT_TYPE], "text/html");

        let asset = get(&state, "assets/readiness.js", HeaderMap::new()).await;
        let headers = asset.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "text/javascript");
        assert_eq!(
            headers[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(!headers.contains_key(header::CONTENT_SECURITY_POLICY));

        let text = get(&state, "notes.txt", HeaderMap::new()).await;
        assert_eq!(
            text.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert!(!text.headers().contains_key(header::CACHE_CONTROL));

        let entry = get(&state, "rail", HeaderMap::new()).await;
        assert_eq!(entry.headers()[header::CONTENT_TYPE], "text/html");
        assert_eq!(entry.headers()[header::CACHE_CONTROL], "no-cache");

        let fallback = get(&state, "settings/advanced", HeaderMap::new()).await;
        assert_eq!(fallback.status(), StatusCode::OK);
        assert_eq!(fallback.headers()[header::CACHE_CONTROL], "no-cache");
        let shell = axum::body::to_bytes(fallback.into_body(), usize::MAX)
            .await
            .expect("fallback body");
        assert_eq!(
            &shell[..],
            b"<html><script src='/assets/readiness.js'></script></html>"
        );

        let escaped = get(&state, "../outside.txt", HeaderMap::new()).await;
        assert_eq!(escaped.status(), StatusCode::OK);

        let missing_api = get(&state, "api/unknown", HeaderMap::new()).await;
        assert_eq!(missing_api.status(), StatusCode::NOT_FOUND);

        let etag = asset
            .headers()
            .get(header::ETAG)
            .expect("asset etag")
            .to_str()
            .expect("etag text")
            .to_owned();
        let mut conditional = HeaderMap::new();
        conditional.insert(header::IF_NONE_MATCH, etag.parse().expect("etag header"));
        let fresh = get(&state, "assets/readiness.js", conditional).await;
        assert_eq!(fresh.status(), StatusCode::NOT_MODIFIED);
        let empty = axum::body::to_bytes(fresh.into_body(), usize::MAX)
            .await
            .expect("empty body");
        assert!(empty.is_empty());
    }

    #[tokio::test]
    async fn stop_line_answers_and_refuses_like_the_node_route() {
        let state = Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: None,
            #[cfg(unix)]
            standalone: None,
        });
        let call = |method: Method, body: &'static str| {
            let state = Arc::clone(&state);
            async move {
                let request = Request::builder()
                    .method(method)
                    .uri("/api/stop-line")
                    .header(header::HOST, "127.0.0.1:1")
                    .body(Body::from(body))
                    .expect("request");
                stop_line(State(state), request).await
            }
        };

        let stopped = call(Method::POST, r#"{"text":"@everyone stop"}"#).await;
        assert_eq!(stopped.status(), StatusCode::OK);
        let body = to_bytes(stopped.into_body(), usize::MAX)
            .await
            .expect("stop body");
        assert_eq!(&body[..], br#"{"stop":true}"#);

        let sentence = call(Method::POST, r#"{"text":"stop the server please"}"#).await;
        let body = to_bytes(sentence.into_body(), usize::MAX)
            .await
            .expect("sentence body");
        assert_eq!(&body[..], br#"{"stop":false}"#);

        let typed = call(Method::POST, r#"{"text":42}"#).await;
        assert_eq!(typed.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(typed.into_body(), usize::MAX)
            .await
            .expect("typed body");
        assert_eq!(&body[..], br#"{"error":"text must be a string"}"#);

        let broken = call(Method::POST, "not json").await;
        assert_eq!(broken.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(broken.into_body(), usize::MAX)
            .await
            .expect("broken body");
        assert_eq!(&body[..], br#"{"error":"expected a small JSON body"}"#);

        let wrong_method = call(Method::GET, "").await;
        assert_eq!(wrong_method.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(wrong_method.headers()[header::ALLOW], "POST");
    }

    #[tokio::test]
    async fn time_zone_keeps_the_computer_zone_like_the_node_route() {
        let state = Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: None,
            #[cfg(unix)]
            standalone: None,
        });
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1"));

        let read = time_zone(State(Arc::clone(&state)), Method::GET, headers.clone()).await;
        assert_eq!(read.status(), StatusCode::OK);
        let body = to_bytes(read.into_body(), usize::MAX)
            .await
            .expect("zone body");
        let body: Value = serde_json::from_slice(&body).expect("zone json");
        assert_eq!(body["adopts"], false);
        let zone = body["timeZone"].as_str().expect("zone name");
        assert_eq!(
            crate::time_zone::known_time_zone(zone).as_deref(),
            Some(zone)
        );

        let put = time_zone(State(Arc::clone(&state)), Method::PUT, headers.clone()).await;
        assert_eq!(put.status(), StatusCode::CONFLICT);
        let body = to_bytes(put.into_body(), usize::MAX)
            .await
            .expect("put body");
        assert_eq!(
            &body[..],
            br#"{"error":"This computer tells time in its own time zone."}"#
        );

        let other = time_zone(State(state), Method::POST, headers).await;
        assert_eq!(other.status(), StatusCode::NOT_FOUND);
    }

    fn desktop_state() -> Arc<AppState> {
        Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: None,
            #[cfg(unix)]
            standalone: None,
        })
    }

    fn loopback_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1"));
        headers
    }

    async fn body_json(response: Response) -> Value {
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        serde_json::from_slice(&body).expect("json body")
    }

    #[tokio::test]
    async fn health_session_and_edition_match_the_desktop_contract() {
        let bare = state(Path::new("/nonexistent"));
        let public = health(State(Arc::clone(&bare)), Method::GET, loopback_headers()).await;
        assert_eq!(body_json(public).await, json!({ "app": "openmausbot" }));

        let wrong = health(State(Arc::clone(&bare)), Method::POST, loopback_headers()).await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(wrong.headers()[header::ALLOW], "GET");

        let no_desktop = session(State(Arc::clone(&bare)), Method::GET, loopback_headers()).await;
        assert_eq!(no_desktop.status(), StatusCode::NOT_FOUND);

        let desktop = desktop_state();
        let mine = health(State(Arc::clone(&desktop)), Method::GET, loopback_headers()).await;
        let body = body_json(mine).await;
        assert_eq!(body["app"], "openmausbot");
        assert_eq!(body["pid"], std::process::id());
        assert_eq!(body["static"], false);

        let session_body =
            session(State(Arc::clone(&desktop)), Method::GET, loopback_headers()).await;
        assert_eq!(
            body_json(session_body).await,
            json!({ "kind": "loopback", "scopes": ["admin", "client"], "environmentId": "fixture" })
        );

        let edition_body =
            edition(State(Arc::clone(&desktop)), Method::GET, loopback_headers()).await;
        assert_eq!(
            body_json(edition_body).await,
            json!({ "edition": "oss", "features": [] })
        );

        let mut proxied = loopback_headers();
        proxied.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        let refused = session(State(Arc::clone(&desktop)), Method::GET, proxied).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body_json(refused).await["errorKey"],
            "serverError.auth.proxyPair"
        );

        let catalog =
            team_catalog(State(Arc::clone(&desktop)), Method::GET, loopback_headers()).await;
        assert_eq!(catalog.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            body_json(catalog).await,
            json!({ "error": "The team library is unavailable" })
        );

        let seats_body = seats(State(Arc::clone(&desktop)), Method::GET, loopback_headers()).await;
        assert_eq!(body_json(seats_body).await, json!({ "seats": 0 }));
        let seats_post = seats(
            State(Arc::clone(&desktop)),
            Method::POST,
            loopback_headers(),
        )
        .await;
        assert_eq!(seats_post.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn template_preview_answers_and_refuses() {
        let desktop = Desktop::for_fixture_test([b'k'; 43]);
        let manifest = "---\n{\"botmrr\":2.0,\"name\":\"H\",\"tagline\":\"T\",\"summary\":\"S\",\"requirements\":{},\"team\":{},\"agents\":[{\"key\":\"helper\",\"name\":\"Helper\",\"appearance\":{\"color\":\"blue\"}}]}\n---\n\n# H\n";
        let upload = serde_json::to_vec(&json!({ "files": { "bot.md": manifest } })).unwrap();

        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/share/import?preview=1")
            .header(header::HOST, "127.0.0.1:1")
            .body(Body::from(upload.clone()))
            .expect("request");
        assert!(is_template_preview(&request));
        let response = preview_template(&desktop, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["details"]["scope"], json!("bot"));

        let plain = Request::builder()
            .method(Method::POST)
            .uri("/api/share/import")
            .header(header::HOST, "127.0.0.1:1")
            .body(Body::from(upload))
            .expect("request");
        assert!(!is_template_preview(&plain));
        let response = preview_template(&desktop, plain).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let broken_upload = serde_json::to_vec(&json!({ "files": { "bot.md": "nope" } })).unwrap();
        let broken = Request::builder()
            .method(Method::POST)
            .uri("/api/share/import?preview=1")
            .header(header::HOST, "127.0.0.1:1")
            .body(Body::from(broken_upload))
            .expect("request");
        let response = preview_template(&desktop, broken).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body_json(response).await,
            json!({ "error": "This folder could not be read as a BotMRR v2 template" })
        );

        let no_desktop = botmrr_preview(
            State(state(Path::new("/nonexistent"))),
            Request::builder()
                .method(Method::POST)
                .uri("/api/share/import?preview=1")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(no_desktop.status(), StatusCode::NOT_FOUND);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn team_preview_without_a_catalog_is_unavailable() {
        let desktop = desktop_state();
        let response = team_preview(
            State(Arc::clone(&desktop)),
            RoutePath("demo".to_owned()),
            Method::GET,
            loopback_headers(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            body_json(response).await,
            json!({ "error": "The team could not be loaded" })
        );

        let wrong = team_preview(
            State(Arc::clone(&desktop)),
            RoutePath("demo".to_owned()),
            Method::POST,
            loopback_headers(),
        )
        .await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn router_serves_the_desktop_surface_over_a_real_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = fixture_dir();
        let app = router(
            Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            Some(dir.path().to_owned()),
            None,
            false,
        )
        .expect("router");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let call = |request: String| async move {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect");
            stream.write_all(request.as_bytes()).await.expect("write");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.expect("read");
            String::from_utf8_lossy(&response).into_owned()
        };

        let health = call(format!(
            "GET /api/health HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(health.contains("200 OK"), "{health}");
        assert!(health.contains("\"app\":\"openmausbot\""), "{health}");

        let page = call(format!(
            "GET / HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(page.contains("/assets/readiness.js"), "{page}");

        let body = r#"{"text":"@everyone stop"}"#;
        let stop = call(format!(
            "POST /api/stop-line HTTP/1.1\r\nhost: {address}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await;
        assert!(stop.contains(r#"{"stop":true}"#), "{stop}");

        server.abort();
    }

    #[tokio::test]
    async fn workspace_banner_roundtrips_through_the_route() {
        fn chunk(kind: &str, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind.as_bytes());
            out.extend_from_slice(data);
            out.extend_from_slice(&[0; 4]);
            out
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&12u32.to_be_bytes());
        ihdr.extend_from_slice(&6u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&chunk("IHDR", &ihdr));
        png.extend_from_slice(&chunk("tEXt", b"Secret"));
        png.extend_from_slice(&chunk("IDAT", b"pixels"));
        png.extend_from_slice(&chunk("IEND", &[]));

        let dir = tempfile::tempdir().expect("data dir");
        let state = Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: Some(dir.path().to_owned()),
            #[cfg(unix)]
            standalone: None,
        });
        let call = |method: Method, body: Vec<u8>, headers: &[(&str, &str)]| {
            let state = Arc::clone(&state);
            let mut builder = Request::builder()
                .method(method)
                .uri("/api/workspace/banner")
                .header(header::HOST, "127.0.0.1:1");
            for (name, value) in headers {
                builder = builder.header(*name, *value);
            }
            let request = builder.body(Body::from(body)).expect("request");
            async move { workspace_banner(State(state), request).await }
        };

        let missing = call(Method::GET, Vec::new(), &[]).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let owner = [(
            "x-openmausbot-desktop-owner",
            "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk",
        )];
        let refused = call(Method::PUT, b"GIF89a".to_vec(), &owner).await;
        assert_eq!(refused.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(
            body_json(refused).await,
            json!({ "error": "Use a PNG, JPEG or WebP picture.", "refusal": "format" })
        );

        let saved = call(Method::PUT, png, &owner).await;
        assert_eq!(saved.status(), StatusCode::OK);
        let saved = body_json(saved).await;
        assert_eq!(saved["banner"]["width"], json!(12));
        assert_eq!(saved["banner"]["height"], json!(6));
        let version = saved["banner"]["version"].as_str().unwrap().to_owned();

        let read = call(Method::GET, Vec::new(), &[]).await;
        assert_eq!(read.status(), StatusCode::OK);
        assert_eq!(read.headers()[header::CONTENT_TYPE], "image/png");
        let etag = read.headers()[header::ETAG].to_str().unwrap().to_owned();
        assert_eq!(etag, format!("\"{version}\""));
        let bytes = to_bytes(read.into_body(), usize::MAX)
            .await
            .expect("banner");
        assert!(!bytes.windows(6).any(|w| w == b"Secret"));

        let etag_ref: &str = &etag;
        let fresh = call(Method::GET, Vec::new(), &[("if-none-match", etag_ref)]).await;
        assert_eq!(fresh.status(), StatusCode::NOT_MODIFIED);

        let cleared = call(Method::DELETE, Vec::new(), &owner).await;
        assert_eq!(body_json(cleared).await, json!({ "banner": null }));
        let gone = call(Method::GET, Vec::new(), &[]).await;
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);

        let wrong = call(Method::POST, Vec::new(), &owner).await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn route_guards_and_banner_refusals_match() {
        use crate::banner_check::BannerRefusal as Refusal;

        for (refusal, status, key) in [
            (
                Refusal::Format,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "format",
            ),
            (Refusal::Size, StatusCode::PAYLOAD_TOO_LARGE, "size"),
            (
                Refusal::Dimensions,
                StatusCode::UNPROCESSABLE_ENTITY,
                "dimensions",
            ),
            (
                Refusal::Animated,
                StatusCode::UNPROCESSABLE_ENTITY,
                "animated",
            ),
            (
                Refusal::Damaged,
                StatusCode::UNPROCESSABLE_ENTITY,
                "damaged",
            ),
        ] {
            let response = banner_refusal(refusal);
            assert_eq!(response.status(), status);
            assert_eq!(body_json(response).await["refusal"], json!(key));
        }
        assert_eq!(banner_version("demo.png").len(), 16);
        assert_eq!(banner_version("demo.png"), banner_version("demo.png"));
        assert_ne!(banner_version("demo.png"), banner_version("demo.webp"));
        assert!(banner_name_valid("abc-123.png"));
        assert!(!banner_name_valid("../demo.png"));
        assert!(!banner_name_valid("demo.gif"));
        assert!(!banner_name_valid(".png"));

        let desktop = desktop_state();
        let wrong = session(
            State(Arc::clone(&desktop)),
            Method::POST,
            loopback_headers(),
        )
        .await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
        let wrong = edition(
            State(Arc::clone(&desktop)),
            Method::DELETE,
            loopback_headers(),
        )
        .await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);

        let bare = state(Path::new("/nonexistent"));
        let no_banner = workspace_banner(
            State(Arc::clone(&bare)),
            Request::builder()
                .method(Method::GET)
                .uri("/api/workspace/banner")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(no_banner.status(), StatusCode::NOT_FOUND);

        let dir = tempfile::tempdir().expect("data dir");
        std::fs::write(
            dir.path().join("workspace-banner.json"),
            "{\"name\":\"../evil.png\",\"width\":12,\"height\":6}",
        )
        .unwrap();
        assert!(read_banner_record(dir.path()).is_none());
        std::fs::write(
            dir.path().join("workspace-banner.json"),
            "{\"name\":\"demo.png\",\"width\":0,\"height\":6}",
        )
        .unwrap();
        assert!(read_banner_record(dir.path()).is_none());

        let state = Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: Some(dir.path().to_owned()),
            #[cfg(unix)]
            standalone: None,
        });
        std::fs::write(
            dir.path().join("workspace-banner.json"),
            "{\"name\":\"demo.png\",\"width\":12,\"height\":6}",
        )
        .unwrap();
        let missing_file = workspace_banner(
            State(Arc::clone(&state)),
            Request::builder()
                .method(Method::GET)
                .uri("/api/workspace/banner")
                .header(header::HOST, "127.0.0.1:1")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(missing_file.status(), StatusCode::NOT_FOUND);

        let oversized = workspace_banner(
            State(Arc::clone(&state)),
            Request::builder()
                .method(Method::PUT)
                .uri("/api/workspace/banner")
                .header(header::HOST, "127.0.0.1:1")
                .header("x-openmausbot-desktop-owner", "k".repeat(43))
                .header(header::CONTENT_LENGTH, "500000")
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body_json(oversized).await["refusal"], json!("size"));
    }

    #[tokio::test]
    async fn environment_descriptor_is_public_and_desktop_shaped() {
        let desktop = desktop_state();
        let response = environment(State(Arc::clone(&desktop)), Method::GET).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["environmentId"], json!("fixture"));
        assert_eq!(
            body["capabilities"],
            json!({
                "remoteSessions": true,
                "moveBack": 1,
                "selfUpdate": "desktop-managed",
                "emailSignIn": false,
                "jobs": true,
            })
        );
        assert!(
            body["label"]
                .as_str()
                .is_some_and(|label| !label.is_empty())
        );
        assert_eq!(
            body["platform"],
            json!(crate::environment::platform_name(std::env::consts::OS))
        );

        let wrong = environment(State(Arc::clone(&desktop)), Method::POST).await;
        assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
        let bare = state(Path::new("/nonexistent"));
        let no_desktop = environment(State(bare), Method::GET).await;
        assert_eq!(no_desktop.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn catalog_route_serves_an_open_catalog() {
        let dir = tempfile::tempdir().expect("catalog dir");
        let path = dir.path().join("catalog.json");
        let entry = json!({
            "slug": "demo", "name": "D", "summary": "S", "category": "C",
            "manifest": "teams/demo/team.mausteam.json",
            "readme": "teams/demo/README.md", "skills": [], "members": 1,
        });
        std::fs::write(
            &path,
            serde_json::to_vec(
                &json!({ "format": "openmaus.catalog", "version": 1, "teams": [entry] }),
            )
            .expect("catalog json"),
        )
        .expect("catalog file");
        let catalog = Catalog::open(&path).expect("catalog");
        let state = Arc::new(AppState {
            desktop: Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            community_catalog: Some(catalog),
            static_ready: false,
            static_dir: None,
            data_dir: None,
            #[cfg(unix)]
            standalone: None,
        });
        let response =
            team_catalog(State(Arc::clone(&state)), Method::GET, loopback_headers()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let body = body_json(response).await;
        assert_eq!(body["teams"][0]["slug"], json!("demo"));

        let wrong = team_catalog(State(state), Method::POST, loopback_headers()).await;
        assert_eq!(wrong.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn static_helpers_match_the_node_rules() {
        assert_eq!(mime_for("index.html"), "text/html");
        assert_eq!(mime_for("app.js"), "text/javascript");
        assert_eq!(mime_for("data.json"), "application/json");
        assert_eq!(mime_for("font.woff2"), "font/woff2");
        assert_eq!(mime_for("archive.bin"), "application/octet-stream");
        assert_eq!(entry_file("/"), "/index.html");
        assert_eq!(entry_file("/rail"), "/rail.html");
        assert_eq!(entry_file("/point"), "/point.html");
        assert_eq!(entry_file("/other"), "/other");
        assert_eq!(etag_for(255, 4096), "W/\"ff-1000\"");

        let mut headers = HeaderMap::new();
        assert!(!etag_matches(&headers, "W/\"ff-1000\""));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(etag_matches(&headers, "W/\"ff-1000\""));
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("W/\"aa-1\", W/\"ff-1000\""),
        );
        assert!(etag_matches(&headers, "W/\"ff-1000\""));
        assert!(!etag_matches(&headers, "W/\"ff-1001\""));
    }

    #[cfg(unix)]
    fn standalone_state(dir: &Path) -> Arc<AppState> {
        let desktop = Arc::new(Desktop::for_fixture_test([b'k'; 43]));
        let auth = crate::standalone_sessions::StandaloneAuth::open(Arc::clone(&desktop), dir)
            .expect("standalone sessions");
        Arc::new(AppState {
            desktop: Some(desktop),
            community_catalog: None,
            static_ready: false,
            static_dir: None,
            data_dir: Some(dir.to_owned()),
            standalone: Some(Arc::new(auth)),
        })
    }

    #[cfg(unix)]
    fn standalone_request(
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Request {
        let mut builder = Request::builder().method(method).uri(uri);
        builder = builder.header(header::HOST, "127.0.0.1:1");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body)).expect("request")
    }

    #[cfg(unix)]
    fn loopback_headers_with(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = loopback_headers();
        for (name, value) in pairs {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        headers
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_pairing_redeems_lists_and_revokes() {
        use crate::standalone_sessions as sessions;

        let dir = tempfile::tempdir().expect("data dir");
        let state = standalone_state(dir.path());

        let invite = sessions::pairing_collection(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/auth/pairing",
                &[("x-openmausbot-desktop-owner", &"k".repeat(43))],
                br#"{"scopes":["client"]}"#.to_vec(),
            ),
        )
        .await;
        assert_eq!(invite.status(), StatusCode::OK);
        let invite = body_json(invite).await;
        let credential = invite["credential"]
            .as_str()
            .expect("credential")
            .to_owned();
        let code = invite["code"].as_str().expect("code").to_owned();
        assert!(
            !invite["serverName"]
                .as_str()
                .expect("server name")
                .is_empty()
        );

        let listed_pairings = sessions::pairing_collection(
            State(Arc::clone(&state)),
            standalone_request(Method::GET, "/api/auth/pairing", &[], Vec::new()),
        )
        .await;
        assert_eq!(listed_pairings.status(), StatusCode::OK);
        assert_eq!(
            body_json(listed_pairings).await["pairings"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let plain = sessions::exchange_legacy(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/pair",
                &[("content-type", "text/plain")],
                br#"{"credential":"x"}"#.to_vec(),
            ),
        )
        .await;
        assert_eq!(plain.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(body_json(plain).await["code"], "pairing_bad_request");

        let pairing = sessions::exchange_legacy(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/pair",
                &[("content-type", "application/json")],
                format!(
                    r#"{{"credential":{credential:?},"deviceName":"Fixture phone","platform":"ios","pairRequestId":"attempt-01"}}"#,
                )
                .into_bytes(),
            ),
        )
        .await;
        assert_eq!(pairing.status(), StatusCode::OK);
        let pairing = body_json(pairing).await;
        let token = pairing["token"].as_str().expect("token").to_owned();
        let id = pairing["device"]["id"].as_str().expect("id").to_owned();
        assert_eq!(pairing["device"]["name"], "Fixture phone");

        let retry = sessions::exchange_legacy(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/pair",
                &[("content-type", "application/json")],
                format!(
                    r#"{{"credential":{credential:?},"deviceName":"Fixture phone","pairRequestId":"attempt-01"}}"#,
                )
                .into_bytes(),
            ),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::OK);
        assert_eq!(body_json(retry).await["token"], token);

        let typed = sessions::exchange_pair(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/auth/pair",
                &[("content-type", "application/json")],
                format!(r#"{{"code":{code:?},"attemptId":"{id}"}}"#).into_bytes(),
            ),
        )
        .await;
        assert_eq!(typed.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(typed).await["code"], "pairing_code_wrong");

        let bearer = format!("Bearer {token}");
        let identity = session(
            State(Arc::clone(&state)),
            Method::GET,
            loopback_headers_with(&[("authorization", bearer.as_str())]),
        )
        .await;
        assert_eq!(identity.status(), StatusCode::OK);
        let identity = body_json(identity).await;
        assert_eq!(identity["kind"], "session");
        assert_eq!(identity["id"], id);
        assert_eq!(identity["scopes"], json!(["client"]));

        let denied = sessions::list_sessions(
            State(Arc::clone(&state)),
            standalone_request(
                Method::GET,
                "/api/auth/sessions",
                &[("authorization", bearer.as_str())],
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body_json(denied).await["errorKey"],
            "serverError.auth.lacksScope"
        );

        let mint_denied = sessions::pairing_collection(
            State(Arc::clone(&state)),
            standalone_request(
                Method::POST,
                "/api/auth/pairing",
                &[("authorization", bearer.as_str())],
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(mint_denied.status(), StatusCode::FORBIDDEN);

        let listed = sessions::list_sessions(
            State(Arc::clone(&state)),
            standalone_request(Method::GET, "/api/auth/sessions", &[], Vec::new()),
        )
        .await;
        assert_eq!(listed.status(), StatusCode::OK);
        let listed = body_json(listed).await;
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(listed["current"], Value::Null);

        let revoked = sessions::revoke_session(
            State(Arc::clone(&state)),
            standalone_request(
                Method::DELETE,
                &format!("/api/auth/sessions/{id}"),
                &[("x-openmausbot-desktop-owner", &"k".repeat(43))],
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(revoked.status(), StatusCode::OK);

        let missing = sessions::revoke_session(
            State(Arc::clone(&state)),
            standalone_request(
                Method::DELETE,
                &format!("/api/auth/sessions/{id}"),
                &[("x-openmausbot-desktop-owner", &"k".repeat(43))],
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let gone = session(
            State(Arc::clone(&state)),
            Method::GET,
            loopback_headers_with(&[("authorization", bearer.as_str())]),
        )
        .await;
        assert_eq!(gone.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(gone).await["code"], "session_revoked");

        let cancel_missing = sessions::cancel_pairing(
            State(Arc::clone(&state)),
            standalone_request(
                Method::DELETE,
                "/api/auth/pairing/no-such-id",
                &[("x-openmausbot-desktop-owner", &"k".repeat(43))],
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(cancel_missing.status(), StatusCode::NOT_FOUND);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_pairing_served_over_a_real_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().expect("data dir");
        let app = router_with_data_dir(
            Some(Arc::new(Desktop::for_fixture_test([b'k'; 43]))),
            None,
            None,
            false,
            Some(dir.path().to_owned()),
        )
        .expect("router");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let call = |request: String| async move {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect");
            stream.write_all(request.as_bytes()).await.expect("write");
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.expect("read");
            String::from_utf8_lossy(&response).into_owned()
        };
        let body_of = |response: &str| {
            let (_, body) = response.split_once("\r\n\r\n").expect("body");
            serde_json::from_str::<Value>(body).expect("json")
        };

        let owner = "k".repeat(43);
        let invite_body = r#"{"scopes":["client"]}"#;
        let invite = call(format!(
            "POST /api/auth/pairing HTTP/1.1\r\nhost: {address}\r\nx-openmausbot-desktop-owner: {owner}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{invite_body}",
            invite_body.len(),
        ))
        .await;
        assert!(invite.contains("200 OK"), "{invite}");
        let invite = body_of(&invite);
        let credential = invite["credential"]
            .as_str()
            .expect("credential")
            .to_owned();

        let pairing_body = format!(
            r#"{{"credential":{credential:?},"deviceName":"Socket phone","platform":"android"}}"#
        );
        let pairing = call(format!(
            "POST /api/pair HTTP/1.1\r\nhost: {address}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{pairing_body}",
            pairing_body.len(),
        ))
        .await;
        assert!(pairing.contains("200 OK"), "{pairing}");
        let pairing = body_of(&pairing);
        let token = pairing["token"].as_str().expect("token").to_owned();
        let id = pairing["device"]["id"].as_str().expect("id").to_owned();

        let scoped = call(format!(
            "GET /api/auth/sessions HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(scoped.contains("403 Forbidden"), "{scoped}");

        let identity = call(format!(
            "GET /api/auth/session HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(identity.contains("200 OK"), "{identity}");
        assert_eq!(body_of(&identity)["id"], id);

        let revoked = call(format!(
            "DELETE /api/auth/sessions/{id} HTTP/1.1\r\nhost: {address}\r\nx-openmausbot-desktop-owner: {owner}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(revoked.contains("200 OK"), "{revoked}");

        let gone = call(format!(
            "GET /api/auth/session HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
        ))
        .await;
        assert!(gone.contains("401 Unauthorized"), "{gone}");

        server.abort();
    }
}
