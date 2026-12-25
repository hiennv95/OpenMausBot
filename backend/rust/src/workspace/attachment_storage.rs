use super::attachments::attachments_max_bytes;
use super::phone_history::no_route;
use super::{CompanionRead, ReadGrant, folder, workspace_grant};
use crate::desktop::{Desktop, FixturePeer};
use axum::extract::{Extension, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use omb_backend::workspace_lease::WorkspaceLease;
use regex::Regex;
use rustix::fs::{AtFlags, Dir, FileType, Mode, openat, statat};
use serde_json::json;
use std::fs::File;
use std::io;
use std::sync::{Arc, LazyLock};
use tokio::sync::Mutex;

const ORIGINALS: &str = "attachment-originals";
const PARTIAL_MAX_AGE_MS: i128 = 60 * 60 * 1000;
const CLEAR_UNAVAILABLE: &str =
    "Clearing stored files is not available on this server yet, so nothing was removed.";

#[derive(Clone)]
struct Storage {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/attachment-storage", any(storage))
        .with_state(Storage { desktop, lease })
}

fn partial_name(name: &str) -> bool {
    static PARTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\.openmaus-upload-[0-9a-f-]+-[0-9a-f-]+\.partial$").expect("partial name")
    });
    PARTIAL.is_match(name)
}

fn mtime_ms(stat: &rustix::fs::Stat) -> i128 {
    i128::from(stat.st_mtime) * 1000 + i128::from(stat.st_mtime_nsec) / 1_000_000
}

/// The store's regular files, less partial uploads an hour old, which Node's scan unlinks and stops counting.
fn committed_bytes(dir: &File, now_ms: i128) -> io::Result<u64> {
    let mut bytes = 0u64;
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let Ok(stat) = statat(dir, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            continue;
        }
        if partial_name(&entry.file_name().to_string_lossy())
            && now_ms - mtime_ms(&stat) >= PARTIAL_MAX_AGE_MS
        {
            continue;
        }
        bytes = bytes.saturating_add(stat.st_size.max(0) as u64);
    }
    Ok(bytes)
}

/// `keptOriginalsBytes`: every entry of the kept-originals folder, as `statSync` sizes it.
fn kept_originals_bytes(root: &File) -> u64 {
    let Ok(dir) = openat(root, ORIGINALS, folder::DIR, Mode::empty()) else {
        return 0;
    };
    let dir = File::from(dir);
    let Ok(entries) = Dir::read_from(&dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| !matches!(entry.file_name().to_bytes(), b"." | b".."))
        .filter_map(|entry| statat(&dir, entry.file_name(), AtFlags::empty()).ok())
        .map(|stat| stat.st_size.max(0) as u64)
        .fold(0, u64::saturating_add)
}

/// `attachmentStorageUsage`: the store against its ceiling. The attachments folder is made as Node's
/// `ensureAttachmentsDir` makes it.
fn usage(root: &File, now_ms: i128) -> io::Result<serde_json::Value> {
    let attachments = folder::ensure_private_dir(root, "attachments")?;
    let used = committed_bytes(&attachments, now_ms)?.saturating_add(kept_originals_bytes(root));
    Ok(json!({ "usedBytes": used, "maxBytes": attachments_max_bytes() }))
}

fn now_ms() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |at| i128::try_from(at.as_millis()).unwrap_or(i128::MAX))
}

/// Admin scope, as pinned Node's default: the owner, a paired phone, or a session holding admin.
fn writer(
    desktop: &Desktop,
    request: &Request,
    companion: bool,
) -> Result<ReadGrant, Box<Response>> {
    if companion {
        return Ok(ReadGrant::Companion);
    }
    if let Some(sessions) = desktop.session_authority()
        && let Some(session) = sessions.write_admin_session(request.headers())?
    {
        return Ok(ReadGrant::Session(Box::new(session)));
    }
    match desktop.authorize_fixture_mutation(request.headers()) {
        Ok(FixturePeer::Local) => Ok(ReadGrant::Owner),
        Ok(FixturePeer::Companion) => Ok(ReadGrant::Companion),
        Err(refusal) => Err(Box::new(crate::protocol::refusal_response(refusal))),
    }
}

async fn storage(
    State(storage): State<Storage>,
    companion: Option<Extension<CompanionRead>>,
    request: Request,
) -> Response {
    match *request.method() {
        Method::GET => {
            let grant = match workspace_grant(&storage.desktop, request.headers(), true, companion)
            {
                Ok(grant) => grant,
                Err(refusal) => return *refusal,
            };
            let lease = storage.lease.clone().lock_owned().await;
            let measured = tokio::task::spawn_blocking(move || {
                lease.ensure_current()?;
                usage(&lease.open_root()?, now_ms())
            })
            .await
            .unwrap_or_else(|error| Err(io::Error::other(error)));
            grant.response(match measured {
                Ok(body) => (StatusCode::OK, Json(body)).into_response(),
                Err(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "attachment storage could not be read" })),
                )
                    .into_response(),
            })
        }
        Method::POST => {
            let grant = match writer(&storage.desktop, &request, companion.is_some()) {
                Ok(grant) => grant,
                Err(refusal) => return *refusal,
            };
            grant.response(
                (
                    StatusCode::NOT_IMPLEMENTED,
                    Json(json!({ "error": CLEAR_UNAVAILABLE })),
                )
                    .into_response(),
            )
        }
        _ if companion.is_some() => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("no route: {} {}", request.method(), request.uri().path())
            })),
        )
            .into_response(),
        _ => no_route(&storage.desktop, &request),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::header;
    use tower::ServiceExt;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const PATH: &str = "/api/attachment-storage";

    fn routes(dir: &std::path::Path) -> Router {
        let lease = WorkspaceLease::acquire(dir).expect("fixture lease");
        router(
            Arc::new(Desktop::for_fixture_test([b'a'; 43])),
            Arc::new(Mutex::new(lease)),
        )
    }

    fn request(method: &str, owner: bool) -> axum::http::request::Builder {
        let builder = Request::builder()
            .method(method)
            .uri(PATH)
            .header(header::HOST, "127.0.0.1:9");
        if owner {
            builder
                .header(header::ORIGIN, "http://127.0.0.1:9")
                .header("x-openmausbot-desktop-owner", OWNER)
        } else {
            builder
        }
    }

    async fn answer(router: Router, request: Request) -> (StatusCode, serde_json::Value) {
        let response = router.oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn set_mtime(path: &std::path::Path, ago_ms: u64) {
        let at = std::time::SystemTime::now() - std::time::Duration::from_millis(ago_ms);
        File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(at)
            .expect("mtime");
    }

    #[test]
    fn partial_names_match_node() {
        assert!(partial_name(".openmaus-upload-0a-1b.partial"));
        assert!(partial_name(".OPENMAUS-UPLOAD-0A-1B.PARTIAL"));
        assert!(!partial_name("openmaus-upload-0a-1b.partial"));
        assert!(!partial_name(".openmaus-upload-0g-1b.partial"));
        assert!(!partial_name(".openmaus-upload-0a.partial"));
    }

    #[test]
    fn usage_counts_files_and_kept_originals_but_not_stale_partials_or_links() {
        let dir = tempfile::tempdir().unwrap();
        let attachments = dir.path().join("attachments");
        std::fs::create_dir(&attachments).unwrap();
        std::fs::write(attachments.join("a.png"), [0u8; 10]).unwrap();
        std::fs::write(
            attachments.join(".openmaus-upload-0a-1b.partial"),
            [0u8; 100],
        )
        .unwrap();
        let stale = attachments.join(".openmaus-upload-0a-2c.partial");
        std::fs::write(&stale, [0u8; 1000]).unwrap();
        set_mtime(&stale, 2 * 60 * 60 * 1000);
        std::fs::create_dir(attachments.join("folder")).unwrap();
        std::os::unix::fs::symlink(attachments.join("a.png"), attachments.join("link.png"))
            .unwrap();
        let kept = dir.path().join(ORIGINALS);
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(kept.join("b.md"), [0u8; 7]).unwrap();
        let root = File::open(dir.path()).unwrap();
        let body = usage(&root, now_ms()).unwrap();
        assert_eq!(body["usedBytes"], 117);
        assert_eq!(body["maxBytes"], attachments_max_bytes());
        assert!(stale.exists(), "a read never removes a file");
    }

    #[test]
    fn usage_makes_a_private_attachments_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = File::open(dir.path()).unwrap();
        assert_eq!(usage(&root, now_ms()).unwrap()["usedBytes"], 0);
        let made = std::fs::metadata(dir.path().join("attachments")).unwrap();
        assert!(made.is_dir());
        assert_eq!(made.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn a_kept_originals_link_out_of_the_data_folder_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("big"), [0u8; 50]).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(ORIGINALS)).unwrap();
        let root = File::open(dir.path()).unwrap();
        assert_eq!(kept_originals_bytes(&root), 0);
    }

    #[tokio::test]
    async fn the_owner_reads_usage_and_a_clear_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let attachments = dir.path().join("attachments");
        std::fs::create_dir(&attachments).unwrap();
        let old = attachments.join("old.png");
        std::fs::write(&old, [0u8; 4]).unwrap();
        set_mtime(&old, 60 * 60 * 1000);
        let app = routes(dir.path());
        let (status, body) = answer(
            app.clone(),
            request("GET", true).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["usedBytes"], 4);
        let (status, body) = answer(app, request("POST", true).body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], CLEAR_UNAVAILABLE);
        assert!(old.exists());
    }

    #[tokio::test]
    async fn a_clear_without_the_owner_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let app = routes(dir.path());
        let (status, _) = answer(
            app.clone(),
            request("POST", false)
                .header(header::ORIGIN, "http://127.0.0.1:9")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = answer(
            app,
            Request::builder()
                .method("GET")
                .uri(PATH)
                .header(header::HOST, "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_ne!(status, StatusCode::OK);
        assert!(!dir.path().join("attachments").exists());
    }

    #[tokio::test]
    async fn a_forged_companion_is_refused_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let app = routes(dir.path());
        for method in ["GET", "POST"] {
            let (status, _) = answer(
                app.clone(),
                request(method, false)
                    .header("x-openmausbot-companion", "1")
                    .header("x-openmausbot-companion-device", "phone-1")
                    .header("x-openmausbot-companion-auth", "guess")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
        }
        assert!(!dir.path().join("attachments").exists());
    }
}
