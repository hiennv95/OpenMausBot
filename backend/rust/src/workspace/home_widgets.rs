//! `GET /api/home-widgets` and `DELETE /api/home-widgets/<id>` as pinned Node serves them (routes/home-widgets.ts,
//! home-widgets/store.ts): the widgets bots pinned for phones' home screens, listed to whoever reads their chat and
//! removed only by someone who may edit the bot. Pinning and unpinning from a bot's turn are not served here.
use super::read_grant::{ReadGrant, Visibility, caller};
use super::{CompanionRead, Workspace, folder};
use crate::desktop::Desktop;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use omb_backend::registry::{Part, ReadError, read_leased_part};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const FILE: &str = "home-widgets.json";
const LIST: &str = "/api/home-widgets";
/// Pinned Node keeps at most 40 widgets of at most 8 000 characters each; anything far past that is not its file.
const MAX_FILE: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Widgets {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
) -> Router {
    Router::new()
        .route(LIST, any(serve))
        .route("/api/home-widgets/{id}", any(serve))
        .with_state(Widgets {
            desktop,
            lease,
            workspace,
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(body),
    )
        .into_response()
}

fn error(status: StatusCode, text: &str) -> Response {
    answer(status, json!({ "error": text }))
}

/// Pinned Node's `HOME_WIDGET_ID`: `/^hw[A-Za-z0-9]{6,32}$/`.
fn widget_id(id: &str) -> bool {
    id.strip_prefix("hw").is_some_and(|rest| {
        (6..=32).contains(&rest.len()) && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// The one widget a path names: pinned Node's `/^\/api\/home-widgets\/([^/]+)$/`.
fn named(path: &str) -> Option<&str> {
    path.strip_prefix("/api/home-widgets/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// Pinned Node's `CLIENT_ALLOW` for these routes: a chat-only session lists them and asks to remove one by a well-formed
/// id; anything else needs the admin scope.
fn client_route(method: &Method, path: &str) -> bool {
    (method == Method::GET && path == LIST)
        || (method == Method::DELETE && named(path).is_some_and(widget_id))
}

/// One widget as pinned Node's store keeps it when it reads the file.
fn kept(widget: &Value) -> bool {
    widget["id"].as_str().is_some_and(widget_id)
        && widget["botId"].is_string()
        && widget["threadId"].is_string()
        && widget["title"].is_string()
        && matches!(widget["size"].as_str(), Some("small" | "medium" | "large"))
        && widget["root"]["type"].is_string()
}

/// Pinned Node's `homeWidgetVisible`: the widget's bot and chat are both ones this viewer reads.
fn visible(widget: &Value, visibility: &Visibility) -> bool {
    let (Some(bot), Some(thread)) = (widget["botId"].as_str(), widget["threadId"].as_str()) else {
        return false;
    };
    visibility.everything() || visibility.bot(bot) && visibility.thread(thread)
}

/// What the file holds: `None` when it is there but is not one pinned Node reads, which it then treats as empty and
/// never writes over.
fn parse(bytes: &[u8]) -> Option<Vec<Value>> {
    let parsed: Value = serde_json::from_str(&String::from_utf8_lossy(bytes)).ok()?;
    if parsed["version"].as_f64() != Some(1.0) {
        return None;
    }
    let widgets = parsed["widgets"].as_array()?;
    Some(
        widgets
            .iter()
            .filter(|widget| kept(widget))
            .cloned()
            .collect(),
    )
}

fn read(lease: &WorkspaceLease) -> io::Result<Option<Vec<Value>>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    match folder::read(&root, FILE, MAX_FILE) {
        Ok(bytes) => Ok(parse(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(Vec::new())),
        Err(_) => Ok(None),
    }
}

fn save(lease: &WorkspaceLease, widgets: &[Value]) -> io::Result<()> {
    let text = serde_json::to_string(&json!({ "version": 1, "widgets": widgets }))?;
    folder::write_private_atomic(
        &lease.open_root()?,
        FILE,
        ".home-widgets.json.",
        text.as_bytes(),
    )
}

pub(super) fn remove_for_bot(lease: &WorkspaceLease, bot: &str) -> io::Result<Vec<String>> {
    let mut widgets = read(lease)?.unwrap_or_default();
    let mut removed = Vec::new();
    widgets.retain(|widget| {
        if widget["botId"] != bot {
            return true;
        }
        removed.push(
            widget["id"]
                .as_str()
                .expect("validated widget id")
                .to_owned(),
        );
        false
    });
    if !removed.is_empty() {
        save(lease, &widgets)?;
    }
    Ok(removed)
}

fn roster(lease: &WorkspaceLease) -> io::Result<Map<String, Value>> {
    let mut roster = Map::new();
    for (key, part) in [("bots", Part::Bots), ("groups", Part::Rooms)] {
        let records = match read_leased_part(lease, part) {
            Ok(records) => records,
            Err(ReadError::File(error)) if error.kind() == io::ErrorKind::NotFound => json!([]),
            Err(_) => return Err(io::Error::other("roster")),
        };
        roster.insert(key.into(), records);
    }
    Ok(roster)
}

fn visibility(grant: &ReadGrant, lease: &WorkspaceLease) -> io::Result<Visibility> {
    if grant.member() {
        Ok(grant.visibility(&roster(lease)?))
    } else {
        Ok(grant.visibility(&Map::new()))
    }
}

async fn serve(
    State(routes): State<Widgets>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let path = uri.path();
    let grant = match caller(
        &routes.desktop,
        &headers,
        companion.is_some(),
        client_route(&method, path),
        method != Method::GET,
    ) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let answer = answer_for(&routes, &grant, &method, path).await;
    grant.response(answer)
}

async fn answer_for(routes: &Widgets, grant: &ReadGrant, method: &Method, path: &str) -> Response {
    let unavailable = || {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pinned widgets could not be read or saved",
        )
    };
    if path == LIST {
        if method != Method::GET {
            return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        let lease = routes.lease.lock().await;
        let (Ok(visibility), Ok(stored)) = (visibility(grant, &lease), read(&lease)) else {
            return unavailable();
        };
        let widgets: Vec<Value> = stored
            .unwrap_or_default()
            .into_iter()
            .filter(|widget| visible(widget, &visibility))
            .collect();
        return answer(StatusCode::OK, json!({ "widgets": widgets }));
    }
    let Some(id) = named(path) else {
        return error(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"));
    };
    if method != Method::DELETE {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let lease = routes.lease.lock().await;
    let (Ok(visibility), Ok(stored)) = (visibility(grant, &lease), read(&lease)) else {
        return unavailable();
    };
    // A file pinned Node cannot read holds no widget it would remove, and nothing is written over it.
    let widgets = stored.unwrap_or_default();
    // A widget of a chat this viewer can't read answers as a missing one, so ids can't probe what others pinned.
    if !widgets
        .iter()
        .any(|widget| widget["id"] == id && visible(widget, &visibility))
    {
        return error(StatusCode::NOT_FOUND, "That widget is no longer pinned.");
    }
    // Off a Team Cloud pinned Node lets an admin edit every bot they see and a member only chat with it.
    if !grant.admin() {
        return error(
            StatusCode::FORBIDDEN,
            "Only someone who can edit this bot can remove its widgets.",
        );
    }
    let left: Vec<Value> = widgets
        .into_iter()
        .filter(|widget| widget["id"] != id)
        .collect();
    if save(&lease, &left).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error");
    }
    if let Some(workspace) = &routes.workspace {
        let mut state = workspace.state.lock().expect("workspace lock");
        workspace.publish_frame(&mut state, "home-widget.deleted", json!({ "id": id }));
    }
    answer(StatusCode::OK, json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn request(method: &str, path: &str, credential: Option<&str>) -> Request<Body> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1");
        match credential {
            Some(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
            None => request.header("x-openmausbot-desktop-owner", OWNER),
        }
        .body(Body::empty())
        .unwrap()
    }

    async fn said(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn widget(id: &str, bot: &str, thread: &str) -> Value {
        json!({ "id": id, "botId": bot, "threadId": thread, "title": "t", "size": "small",
            "root": { "type": "Card", "id": "c" }, "createdAt": 1, "updatedAt": 2 })
    }

    struct Fixture {
        directory: tempfile::TempDir,
        app: Router,
        workspace: Arc<Workspace>,
        member: String,
        _sessions: Arc<crate::standalone_sessions::StandaloneAuth>,
    }

    fn fixture(file: Option<&str>) -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        std::fs::write(
            dir.join("bots.json"),
            json!([
                { "id": "open", "threadId": "open-chat", "tasks": [{ "threadId": "open-task" }] },
                { "id": "secret", "threadId": "secret-chat", "tasks": [], "visibility": "admins" }
            ])
            .to_string(),
        )
        .unwrap();
        if let Some(file) = file {
            std::fs::write(dir.join(FILE), file).unwrap();
        }
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        let (authority, member, _) =
            crate::standalone_sessions::StandaloneAuth::read_test_session(desktop.clone(), dir);
        desktop.bind_sessions(&authority).unwrap();
        let lease = Arc::new(Mutex::new(WorkspaceLease::acquire(dir).unwrap()));
        let workspace = Arc::new(Workspace::from_fixture(super::super::Fixture {
            epoch: "widgets".into(),
            snapshot: Map::new(),
        }));
        Fixture {
            app: router(desktop, lease, Some(workspace.clone())),
            workspace,
            directory,
            member,
            _sessions: authority,
        }
    }

    fn stored(widgets: &[Value]) -> String {
        json!({ "version": 1, "widgets": widgets }).to_string()
    }

    fn ids(body: &Value) -> Vec<Value> {
        body["widgets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|widget| widget["id"].clone())
            .collect()
    }

    #[test]
    fn ids_and_paths_match_pinned_node() {
        assert!(widget_id("hwAbc123"));
        assert!(widget_id(&format!("hw{}", "a".repeat(32))));
        assert!(!widget_id(&format!("hw{}", "a".repeat(33))));
        assert!(!widget_id("hwAbc12"));
        assert!(!widget_id("hwAbc12-"));
        assert!(!widget_id("hwAbc123\n"));
        assert!(!widget_id("Hwabc123"));
        assert!(!widget_id("hwÄbcdef1"));
        assert_eq!(named("/api/home-widgets/x"), Some("x"));
        assert_eq!(named("/api/home-widgets/"), None);
        assert_eq!(named("/api/home-widgets/a/b"), None);
        assert!(client_route(&Method::GET, LIST));
        assert!(client_route(&Method::DELETE, "/api/home-widgets/hwAbc123"));
        assert!(!client_route(&Method::DELETE, "/api/home-widgets/hwAbc"));
        assert!(!client_route(&Method::DELETE, LIST));
        assert!(!client_route(&Method::POST, LIST));
        assert!(!client_route(&Method::GET, "/api/home-widgets/hwAbc123"));
    }

    #[test]
    fn a_file_pinned_node_cannot_read_is_empty_and_bad_entries_are_dropped() {
        for bad in [
            "",
            "null",
            "[]",
            "{}",
            r#"{"version":2,"widgets":[]}"#,
            r#"{"version":"1","widgets":[]}"#,
            r#"{"version":1,"widgets":{}}"#,
            "{not json",
        ] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
        assert_eq!(parse(br#"{"version":1.0,"widgets":[]}"#), Some(Vec::new()));
        let good = widget("hwAbc123", "open", "open-chat");
        let mut cases = vec![json!(null), json!("hwAbc123"), json!([])];
        for (field, value) in [
            ("id", json!("bad")),
            ("botId", json!(1)),
            ("threadId", Value::Null),
            ("title", json!(["t"])),
            ("size", json!("huge")),
            ("root", json!("Card")),
            ("root", json!({ "type": 1 })),
        ] {
            let mut one = good.clone();
            one[field] = value;
            cases.push(one);
        }
        cases.push(good.clone());
        let text = stored(&cases);
        assert_eq!(parse(text.as_bytes()), Some(vec![good]));
    }

    #[tokio::test]
    async fn a_member_lists_only_widgets_of_chats_they_read() {
        let file = stored(&[
            widget("hwOpen0001", "open", "open-chat"),
            widget("hwTask0001", "open", "open-task"),
            widget("hwSecret01", "secret", "secret-chat"),
            widget("hwGone0001", "deleted", "deleted-chat"),
            widget("hwMixed001", "open", "secret-chat"),
        ]);
        let fixture = fixture(Some(&file));
        let send = |request| fixture.app.clone().oneshot(request);
        let (status, body) = said(
            send(request("GET", LIST, Some(&fixture.member)))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&body), vec![json!("hwOpen0001"), json!("hwTask0001")]);
        let (status, body) = said(send(request("GET", LIST, None)).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["widgets"].as_array().unwrap().len(), 5);
        assert_eq!(
            body["widgets"][0],
            widget("hwOpen0001", "open", "open-chat")
        );
    }

    #[tokio::test]
    async fn without_a_restricted_bot_a_member_sees_every_widget() {
        let file = stored(&[
            widget("hwOpen0001", "open", "open-chat"),
            widget("hwGone0001", "deleted", "deleted-chat"),
        ]);
        let fixture = fixture(Some(&file));
        std::fs::write(
            fixture.directory.path().join("bots.json"),
            json!([{ "id": "open", "threadId": "open-chat", "tasks": [] }]).to_string(),
        )
        .unwrap();
        let (_, body) = said(
            fixture
                .app
                .clone()
                .oneshot(request("GET", LIST, Some(&fixture.member)))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(ids(&body), vec![json!("hwOpen0001"), json!("hwGone0001")]);
    }

    #[tokio::test]
    async fn only_an_admin_removes_a_widget_and_a_hidden_one_reads_as_missing() {
        let file = stored(&[
            widget("hwOpen0001", "open", "open-chat"),
            widget("hwSecret01", "secret", "secret-chat"),
            widget("hwOpen0001", "open", "open-task"),
        ]);
        let fixture = fixture(Some(&file));
        let dir = fixture.directory.path();
        let send = |request| fixture.app.clone().oneshot(request);
        let member = Some(fixture.member.as_str());

        let (status, body) = said(
            send(request("DELETE", "/api/home-widgets/hwSecret01", member))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body),
            (
                StatusCode::NOT_FOUND,
                json!({ "error": "That widget is no longer pinned." })
            )
        );
        let (status, body) = said(
            send(request("DELETE", "/api/home-widgets/hwOpen0001", member))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body),
            (
                StatusCode::FORBIDDEN,
                json!({ "error": "Only someone who can edit this bot can remove its widgets." })
            )
        );
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), file);
        let (status, _) = said(
            send(request("DELETE", "/api/home-widgets/hwOpen", member))
                .await
                .unwrap(),
        )
        .await;
        assert_ne!(status, StatusCode::OK);
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), file);

        let (status, body) = said(
            send(request("DELETE", "/api/home-widgets/hwNone0001", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "That widget is no longer pinned.");
        let (status, body) = said(
            send(request("DELETE", "/api/home-widgets/hwOpen0001", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "ok": true })));
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({ "version": 1, "widgets": [widget("hwSecret01", "secret", "secret-chat")] })
        );
        let mode = std::fs::metadata(dir.join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let state = fixture.workspace.state.lock().unwrap();
        let mut frames = state.replay.after(0);
        let frame = frames.next().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(frame.json.as_deref().unwrap()).unwrap(),
            json!({ "kind": "home-widget.deleted", "id": "hwOpen0001", "seq": 1 })
        );
        assert!(frames.next().is_none());
    }

    #[test]
    fn removing_a_bot_returns_its_widget_ids_in_order_only_after_saving() {
        let directory = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let kept = widget("hwOther001", "other", "another-chat");
        save(
            &lease,
            &[
                widget("hwOpen0001", "open", "open-chat"),
                kept.clone(),
                widget("hwOpen0002", "open", "open-task"),
            ],
        )
        .unwrap();
        assert_eq!(
            remove_for_bot(&lease, "open").unwrap(),
            ["hwOpen0001", "hwOpen0002"]
        );
        assert_eq!(read(&lease).unwrap(), Some(vec![kept]));
        assert!(remove_for_bot(&lease, "open").unwrap().is_empty());
        let file = directory.path().join(FILE);
        std::fs::write(&file, "unreadable").unwrap();
        assert!(remove_for_bot(&lease, "open").unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "unreadable");
    }

    #[tokio::test]
    async fn an_unreadable_file_lists_nothing_and_is_never_written_over() {
        let file = r#"{"version":2,"widgets":[{"id":"hwOpen0001"}]}"#;
        let fixture = fixture(Some(file));
        let dir = fixture.directory.path();
        let send = |request| fixture.app.clone().oneshot(request);
        let (status, body) = said(send(request("GET", LIST, None)).await.unwrap()).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "widgets": [] })));
        let (status, _) = said(
            send(request("DELETE", "/api/home-widgets/hwOpen0001", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), file);
    }

    #[tokio::test]
    async fn no_file_lists_nothing_and_other_methods_answer_as_pinned_node() {
        let fixture = fixture(None);
        let send = |request| fixture.app.clone().oneshot(request);
        let (status, body) = said(send(request("GET", LIST, None)).await.unwrap()).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "widgets": [] })));
        for (method, path) in [
            ("POST", LIST),
            ("DELETE", LIST),
            ("GET", "/api/home-widgets/hwOpen0001"),
            ("PATCH", "/api/home-widgets/hwOpen0001"),
        ] {
            let (status, body) = said(send(request(method, path, None)).await.unwrap()).await;
            assert_eq!(
                (status, body),
                (
                    StatusCode::METHOD_NOT_ALLOWED,
                    json!({ "error": "method not allowed" })
                ),
                "{method} {path}"
            );
        }
        assert!(!fixture.directory.path().join(FILE).exists());
    }

    #[tokio::test]
    async fn a_member_is_refused_what_pinned_node_keeps_for_admins() {
        let file = stored(&[widget("hwOpen0001", "open", "open-chat")]);
        let fixture = fixture(Some(&file));
        let send = |request| fixture.app.clone().oneshot(request);
        for (method, path) in [("POST", LIST), ("GET", "/api/home-widgets/hwOpen0001")] {
            let (status, _) = said(
                send(request(method, path, Some(&fixture.member)))
                    .await
                    .unwrap(),
            )
            .await;
            assert!(
                status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
                "{method} {path}: {status}"
            );
        }
    }
}
