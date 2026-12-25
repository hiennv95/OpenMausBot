use super::bot_link_local::LinkSession;
use super::{Reads, error};
use crate::desktop::{Desktop, FixturePeer};
use crate::workspace::{CompanionRead, folder};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rustix::fs::{AtFlags, statat};
use serde_json::{Value, json};
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex};

const FILE: &str = "moved.json";
const READ_MAX: usize = 64 * 1024;
pub(super) const MOVED: &str = "This bot lives on My Cloud now.";
const SCREEN: &str = "/home";
const ENTRY_PAGES: [&str; 2] = ["rail", "point"];
const STILL_CHANGES: [&str; 7] = [
    "/api/move/",
    "/api/cloud-send/",
    "/api/auth/",
    "/api/workspace-backup/",
    "/api/cloud/",
    "/api/sync/",
    "/api/shared-computers/",
];

/// Where this computer's bots went, as `moved.json` names it.
#[derive(Clone, Default)]
struct Marker {
    frozen: bool,
    cloud: Option<String>,
    place: Option<String>,
}

/// The one marker of a move to My Cloud or to a server of the person's own: `moved.json` in the data folder. Pinned
/// Node reads and writes the same file, so each opens a folder the other froze.
pub(crate) struct Freeze {
    root: File,
    state: Mutex<Marker>,
}

pub(super) enum Froze {
    Done,
    Busy(Value),
}

fn named(bytes: &[u8], field: &str) -> Option<String> {
    let value: Value = omb_backend::json_input::from_slice(bytes).ok()?;
    value.get(field)?.as_str().map(str::to_owned)
}

fn marker(root: &File) -> Marker {
    let frozen = statat(root, FILE, AtFlags::empty()).is_ok();
    let kept = frozen
        .then(|| folder::read(root, FILE, READ_MAX).ok())
        .flatten();
    Marker {
        frozen,
        cloud: kept.as_deref().and_then(|bytes| named(bytes, "cloud")),
        place: kept.as_deref().and_then(|bytes| named(bytes, "place")),
    }
}

/// Why no turn starts in this folder: its bots moved away.
pub(super) fn frozen_words(root: &File) -> Option<String> {
    let marker = marker(root);
    marker
        .frozen
        .then(|| moved_refusal(marker.place.as_deref()))
}

impl Freeze {
    pub(crate) fn open(root: File) -> Self {
        let state = Mutex::new(marker(&root));
        Self { root, state }
    }

    fn now(&self) -> Marker {
        self.state.lock().expect("freeze lock").clone()
    }

    /// Writes the marker, then freezes, unless `busy` names work under way. The caller holds the workspace lease, which
    /// a turn also needs to start, so none starts between the check and the freeze.
    pub(super) fn freeze(
        &self,
        cloud: Option<String>,
        place: Option<String>,
        busy: impl FnOnce() -> Option<Value>,
    ) -> io::Result<Froze> {
        let mut state = self.state.lock().expect("freeze lock");
        if !state.frozen {
            if let Some(who) = busy() {
                return Ok(Froze::Busy(who));
            }
            let mut record = json!({"v": 1, "at": crate::workspace::now_ms()?});
            if let Some(cloud) = &cloud {
                record["cloud"] = json!(cloud);
            }
            if let Some(place) = &place {
                record["place"] = json!(place);
            }
            folder::write_private_atomic(
                &self.root,
                FILE,
                &format!("{FILE}.{}.", std::process::id()),
                record.to_string().as_bytes(),
            )?;
            *state = Marker {
                frozen: true,
                cloud,
                place,
            };
        }
        Ok(Froze::Done)
    }

    pub(super) fn thaw(&self) -> io::Result<()> {
        let mut state = self.state.lock().expect("freeze lock");
        if state.frozen {
            folder::remove(&self.root, FILE)?;
            *state = Marker::default();
        }
        Ok(())
    }

    pub(super) fn describe(&self, busy: Option<Value>) -> Value {
        let state = self.now();
        let mut answer = json!({"frozen": state.frozen});
        if state.frozen {
            if let Some(cloud) = state.cloud {
                answer["cloud"] = json!(cloud);
            }
            if let Some(place) = state.place {
                answer["place"] = json!(place);
            }
        }
        if let Some(Value::Object(who)) = busy {
            answer.as_object_mut().expect("object").extend(who);
        }
        answer
    }
}

fn moved_refusal(place: Option<&str>) -> String {
    place.map_or_else(
        || MOVED.to_owned(),
        |place| format!("This bot lives on {place} now."),
    )
}

fn phone_refusal(place: Option<&str>) -> String {
    match place {
        Some(place) => {
            format!("This computer's bots moved to {place}. Open {place} from your phone instead.")
        }
        None => format!(
            "This computer's bots moved to My Cloud. Open {} in the app on this computer to use it from your phone, or open My Cloud.",
            if cfg!(target_os = "macos") {
                "This Mac"
            } else {
                "This PC"
            }
        ),
    }
}

/// Why a frozen server refuses a request, by Node's rule: every change but the move's own, sign-in, the backup that
/// takes things home, the Admin's signed routes, Files and the computers lent to it.
pub(crate) fn refuses(method: &Method, path: &str) -> bool {
    if matches!(
        method.as_str().to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    ) {
        return false;
    }
    // Pinned Node answers a browser extension's pairing before its route table, where the freeze refuses.
    if method == Method::POST
        && matches!(path, "/api/desktop/shared-computer-control" | "/api/pair")
    {
        return false;
    }
    // Pinned Node puts the usage caps route ahead of the route table that holds the freeze.
    if method == Method::PUT && path == "/api/usage/caps" {
        return false;
    }
    // Pinned Node serves owner page files (`publishedPages.serveFile`) ahead of the route table that holds the freeze.
    if path.starts_with("/api/owner-page-files/") {
        return false;
    }
    !STILL_CHANGES.iter().any(|prefix| path.starts_with(prefix))
}

fn screen(path: &str) -> bool {
    let has_extension = path.rsplit_once('.').is_some_and(|(_, ext)| {
        !ext.is_empty() && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    path != SCREEN
        && !ENTRY_PAGES
            .iter()
            .any(|name| path.strip_prefix('/') == Some(name))
        && !has_extension
}

#[derive(Clone)]
pub(crate) struct Gate {
    pub(crate) freeze: Arc<Freeze>,
    pub(crate) desktop: Arc<Desktop>,
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn signed_in(desktop: &Desktop, request: &Request) -> Result<bool, Box<Response>> {
    let headers = request.headers();
    if request.extensions().get::<LinkSession>().is_some() {
        return Ok(true);
    }
    if let Some(sessions) = desktop.session_authority()
        && sessions.read_workspace_session(headers, false)?.is_some()
    {
        return Ok(true);
    }
    Ok(desktop.authorize_write(headers).is_ok())
}

/// Before every route: a frozen server answers a phone paired with it where its bots went, refuses every change but the
/// move's own, and serves only its home screen. It answers nothing for a caller it does not know, so the route's own
/// refusal comes first.
pub(crate) async fn gate(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(gate.freeze.clone());
    let state = gate.freeze.now();
    if !state.frozen {
        return next.run(request).await;
    }
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let companion = request.extensions().get::<CompanionRead>().is_some()
        || gate.desktop.authorize_fixture_read(request.headers()).ok()
            == Some(FixturePeer::Companion);
    if companion && !(method == Method::GET && path == "/api/health") {
        let mut body =
            json!({"error": phone_refusal(state.place.as_deref()), "code": "home_moved"});
        if let Some(place) = &state.place {
            body["place"] = json!(place);
        }
        return (StatusCode::GONE, Json(body)).into_response();
    }
    if path == "/api/move/freeze" {
        return next.run(request).await;
    }
    if refuses(&method, &path) {
        return match signed_in(&gate.desktop, &request) {
            Ok(true) => (
                StatusCode::CONFLICT,
                Json(json!({"error": moved_refusal(state.place.as_deref()), "code": "moved"})),
            )
                .into_response(),
            Ok(false) => next.run(request).await,
            Err(refusal) => *refusal,
        };
    }
    if method == Method::GET
        && !path.starts_with("/api/")
        && !path.starts_with("/.well-known/")
        && screen(&path)
    {
        let mut response = no_store(StatusCode::FOUND.into_response());
        response
            .headers_mut()
            .insert(header::LOCATION, HeaderValue::from_static(SCREEN));
        return response;
    }
    next.run(request).await
}

/// The first bot, then room, that is working now.
pub(super) fn busy(reads: &Reads) -> Option<Value> {
    busy_in(
        &reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot,
    )
}

fn busy_in(snapshot: &serde_json::Map<String, Value>) -> Option<Value> {
    let named = |list: &str, working: &dyn Fn(&Value) -> bool, what: &str| {
        snapshot
            .get(list)?
            .as_array()?
            .iter()
            .find(|entry| working(entry))
            .map(|entry| json!({"busy": entry["name"].as_str().unwrap_or(""), "what": what}))
    };
    named("bots", &|bot| bot["busy"] == true, "bot")
        .or_else(|| named("groups", &|group| group["busyBotId"].is_string(), "room"))
}

pub(super) fn conflict(who: &Value) -> Response {
    let mut body = json!({"error": "A bot is still working."});
    body.as_object_mut()
        .expect("object")
        .extend(who.as_object().cloned().unwrap_or_default());
    (StatusCode::CONFLICT, Json(body)).into_response()
}

pub(super) fn unavailable() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not save this move.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn freeze_in(dir: &std::path::Path) -> Freeze {
        Freeze::open(File::open(dir).unwrap())
    }

    #[test]
    fn a_freeze_is_kept_in_one_private_file_and_read_back_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let freeze = freeze_in(dir.path());
        assert!(matches!(
            freeze
                .freeze(
                    Some("https://a.example".into()),
                    Some("Desk".into()),
                    || None
                )
                .unwrap(),
            Froze::Done
        ));
        let file = dir.path().join(FILE);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            (&kept["v"], &kept["cloud"], &kept["place"]),
            (&json!(1), &json!("https://a.example"), &json!("Desk"))
        );
        let again = freeze_in(dir.path()).describe(None);
        assert_eq!(
            again,
            json!({"frozen": true, "cloud": "https://a.example", "place": "Desk"})
        );
        assert!(
            std::fs::read_dir(dir.path()).unwrap().count() == 1,
            "no staging file is left"
        );
        freeze.thaw().unwrap();
        assert!(!file.exists());
        assert_eq!(
            freeze_in(dir.path()).describe(None),
            json!({"frozen": false})
        );
    }

    #[test]
    fn busy_work_stops_a_freeze_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let freeze = freeze_in(dir.path());
        let who = json!({"busy": "Ann", "what": "bot"});
        let froze = freeze.freeze(None, None, || Some(who.clone())).unwrap();
        assert!(matches!(froze, Froze::Busy(ref found) if *found == who));
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(
            freeze.describe(Some(who.clone())),
            json!({"frozen": false, "busy": "Ann", "what": "bot"})
        );
    }

    #[test]
    fn a_frozen_marker_that_is_a_link_or_unreadable_still_freezes_and_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("elsewhere"),
            r#"{"cloud":"https://x.example"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join(FILE)).unwrap();
        assert_eq!(
            freeze_in(dir.path()).describe(None),
            json!({"frozen": true})
        );
    }

    #[test]
    fn busy_names_the_first_bot_then_the_first_room() {
        let snapshot = json!({"bots": [{"name": "A", "busy": false}, {"name": "B", "busy": true}],
            "groups": [{"name": "R", "busyBotId": "x"}]});
        assert_eq!(
            busy_in(snapshot.as_object().unwrap()),
            Some(json!({"busy": "B", "what": "bot"}))
        );
        let room = json!({"bots": [], "groups": [{"name": "Q", "busyBotId": null}, {"name": "R", "busyBotId": "x"}]});
        assert_eq!(
            busy_in(room.as_object().unwrap()),
            Some(json!({"busy": "R", "what": "room"}))
        );
        assert_eq!(
            busy_in(json!({"bots": [], "groups": []}).as_object().unwrap()),
            None
        );
    }

    #[test]
    fn a_frozen_server_refuses_every_change_but_the_moves_own() {
        let refused = |method: Method, path: &str| refuses(&method, path);
        for path in [
            "/api/bots/b/messages",
            "/api/config",
            "/api/cloud-send",
            "/api/move",
        ] {
            assert!(refused(Method::POST, path), "{path}");
        }
        for path in [
            "/api/move/freeze",
            "/api/cloud-send/chats/verify",
            "/api/auth/logout",
            "/api/workspace-backup/export",
            "/api/cloud/pairing",
            "/api/sync/upload",
            "/api/shared-computers/x",
            "/api/desktop/shared-computer-control",
            "/api/pair",
        ] {
            assert!(!refused(Method::POST, path), "{path}");
        }
        assert!(!refused(Method::GET, "/api/bots") && !refused(Method::OPTIONS, "/api/bots"));
        assert!(refused(Method::PUT, "/api/desktop/shared-computer-control"));
        assert!(
            !screen("/home")
                && !screen("/rail")
                && !screen("/assets/a.js")
                && screen("/settings")
                && screen("/")
        );
    }
}
