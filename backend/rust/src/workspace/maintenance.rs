//! A backup or restore owns one quiet workspace (pinned Node server/workspace-backup-maintenance.ts): it is refused while
//! anything works here, everything else is refused while it runs, and a prepared restore keeps the workspace closed until
//! the server starts again, so nothing is written that the restored folder would not have.

use super::Workspace;
use super::history::LinkSession;
use crate::desktop::{Desktop, FixturePeer};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::OwnedMutexGuard;

const READY: &str = "A workspace restore is ready. Fully quit and reopen OpenMausBot (or restart the hosted server) to finish.";
const RUNNING: &str = "A workspace backup is in progress. Try again when it finishes.";
const BUSY: &str = "Wait for bot turns, approvals, sign-ins, and computer actions to finish before backing up or restoring.";
const FINISHING: &str = "The workspace is still finishing background work. Try again shortly.";

#[derive(Default)]
struct Hold {
    active: bool,
    requests: usize,
    /// Security invariant: every writer of the workspace needs this lease, so keeping it keeps them all out.
    restored: Option<OwnedMutexGuard<WorkspaceLease>>,
}

pub(crate) struct Maintenance {
    workspace: Option<Arc<Workspace>>,
    lease: Arc<tokio::sync::Mutex<WorkspaceLease>>,
    hold: Mutex<Hold>,
}

/// A refusal: its status and body.
pub(super) type Refused = (StatusCode, Value);

/// The workspace while one backup operation owns it; dropping it opens the workspace again.
pub(super) struct Exclusive {
    maintenance: Arc<Maintenance>,
    lease: Option<OwnedMutexGuard<WorkspaceLease>>,
}

impl Exclusive {
    pub(super) fn lease(&self) -> &WorkspaceLease {
        self.lease.as_ref().expect("held until dropped")
    }

    /// The workspace stays closed until the server starts again.
    pub(super) fn keep(mut self) {
        self.maintenance.hold().restored = self.lease.take();
    }
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        let mut hold = self.maintenance.hold();
        if hold.restored.is_none() {
            hold.active = false;
        }
    }
}

struct Answering(Arc<Maintenance>);

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.hold().requests -= 1;
    }
}

/// `workspaceBusyReasons` for what this server runs: turns of bots and of rooms.
fn reasons_in(snapshot: &Map<String, Value>) -> Vec<Value> {
    let list = |key: &str| {
        snapshot
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let bots = list("bots").filter(|bot| bot["busy"] == true).map(|bot| {
        json!({"kind": "turn", "botId": bot["id"], "waitingOnPerson": bot["activity"] == "waiting-on-you"})
    });
    let rooms = list("groups")
        .filter(|room| room["busyBotId"].is_string())
        .map(|room| json!({"kind": "group", "groupId": room["id"]}));
    bots.chain(rooms).collect()
}

fn busy(words: &str, mut reasons: Vec<Value>) -> Refused {
    if reasons.is_empty() {
        reasons.push(json!({"kind": "background"}));
    }
    (
        StatusCode::CONFLICT,
        json!({"error": words, "code": "workspace-busy", "reasons": reasons}),
    )
}

impl Maintenance {
    pub(crate) fn new(
        workspace: Option<Arc<Workspace>>,
        lease: Arc<tokio::sync::Mutex<WorkspaceLease>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            workspace,
            lease,
            hold: Mutex::default(),
        })
    }

    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.hold.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub(super) fn active(&self) -> bool {
        self.hold().active
    }

    /// A restore is prepared and only a new start finishes it.
    pub(crate) fn restored(&self) -> bool {
        self.hold().restored.is_some()
    }

    pub(super) fn reasons(&self) -> Vec<Value> {
        self.workspace.as_ref().map_or_else(Vec::new, |workspace| {
            reasons_in(&workspace.state.lock().expect("workspace lock").snapshot)
        })
    }

    fn unavailable(hold: &Hold) -> Option<Refused> {
        let words = if hold.restored.is_some() {
            READY
        } else {
            RUNNING
        };
        hold.active
            .then(|| (StatusCode::SERVICE_UNAVAILABLE, json!({"error": words})))
    }

    /// Takes the whole workspace, or says why not. A turn needs the lease to start, so none starts once it is held here.
    pub(super) async fn take(self: &Arc<Self>) -> Result<Exclusive, Refused> {
        let reasons = self.reasons();
        {
            let mut hold = self.hold();
            if let Some(refused) = Self::unavailable(&hold) {
                return Err(refused);
            }
            if hold.requests > 0 || !reasons.is_empty() {
                return Err(busy(BUSY, reasons));
            }
            hold.active = true;
        }
        let mut exclusive = Exclusive {
            maintenance: self.clone(),
            lease: None,
        };
        exclusive.lease = Some(self.lease.clone().lock_owned().await);
        let reasons = self.reasons();
        if !reasons.is_empty() {
            return Err(busy(FINISHING, reasons));
        }
        Ok(exclusive)
    }

    fn answering(self: &Arc<Self>) -> Result<Answering, Refused> {
        let mut hold = self.hold();
        if let Some(refused) = Self::unavailable(&hold) {
            return Err(refused);
        }
        hold.requests += 1;
        Ok(Answering(self.clone()))
    }
}

#[derive(Clone)]
pub(crate) struct Closed {
    pub(crate) maintenance: Arc<Maintenance>,
    pub(crate) desktop: Arc<Desktop>,
}

/// What answers whatever a backup does: its own routes, live events, health, and signing sessions out.
fn open(method: &Method, path: &str) -> bool {
    let revokes = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    };
    !path.starts_with("/api/")
        || path.starts_with("/api/workspace-backup/")
        || matches!(path, "/api/events" | "/api/health")
        || (method == Method::GET && path == "/api/auth/sessions")
        || (method == Method::POST && path == "/api/auth/logout")
        || (method == Method::DELETE
            && path
                .strip_prefix("/api/auth/sessions/")
                .is_some_and(revokes))
}

fn known(
    desktop: &Desktop,
    link: bool,
    reading: bool,
    headers: &HeaderMap,
) -> Result<bool, Box<Response>> {
    if link {
        return Ok(true);
    }
    if let Some(sessions) = desktop.session_authority()
        && sessions.read_workspace_session(headers, false)?.is_some()
    {
        return Ok(true);
    }
    Ok(match desktop.authorize_fixture_read(headers) {
        Ok(FixturePeer::Companion) => true,
        Ok(FixturePeer::Local) => reading || desktop.authorize_write(headers).is_ok(),
        Err(_) => false,
    })
}

/// Before every route: counts the requests being answered, and refuses them while a backup or restore owns the workspace.
/// A caller this server does not know gets the route's own refusal.
pub(crate) async fn closed(State(gate): State<Closed>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if open(request.method(), path) {
        return next.run(request).await;
    }
    // Held open for minutes, so it is not waited for; it still writes, so a prepared restore refuses it.
    let held_open = path == "/api/bot-link/sync";
    if held_open && !gate.maintenance.restored() {
        return next.run(request).await;
    }
    let (status, body) = match gate.maintenance.answering() {
        Ok(_answering) => return next.run(request).await,
        Err(refused) => refused,
    };
    let link = request.extensions().get::<LinkSession>().is_some();
    let reading = matches!(*request.method(), Method::GET | Method::HEAD);
    match known(&gate.desktop, link, reading, request.headers()) {
        Ok(true) => (status, Json(body)).into_response(),
        Ok(false) => next.run(request).await,
        Err(refusal) => *refusal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maintenance() -> (tempfile::TempDir, Arc<Maintenance>) {
        let dir = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        (
            dir,
            Maintenance::new(None, Arc::new(tokio::sync::Mutex::new(lease))),
        )
    }

    #[tokio::test]
    async fn a_running_operation_refuses_the_rest_and_opens_the_workspace_when_it_ends() {
        let (_dir, maintenance) = maintenance();
        let exclusive = maintenance.take().await.ok().unwrap();
        let (status, body) = maintenance.answering().err().unwrap();
        assert_eq!((status.as_u16(), body), (503, json!({"error": RUNNING})));
        assert!(maintenance.take().await.is_err());
        drop(exclusive);
        assert!(maintenance.answering().is_ok() && !maintenance.active());
    }

    #[tokio::test]
    async fn a_prepared_restore_keeps_every_writer_out() {
        let (_dir, maintenance) = maintenance();
        maintenance.take().await.ok().unwrap().keep();
        let (_, body) = maintenance.answering().err().unwrap();
        assert_eq!(body, json!({"error": READY}));
        assert!(maintenance.restored() && maintenance.lease.try_lock().is_err());
    }

    #[tokio::test]
    async fn a_request_being_answered_is_waited_for() {
        let (_dir, maintenance) = maintenance();
        let answering = maintenance.answering().ok().unwrap();
        let (status, body) = maintenance.take().await.err().unwrap();
        assert_eq!(status.as_u16(), 409);
        assert_eq!(
            body,
            json!({"error": BUSY, "code": "workspace-busy", "reasons": [{"kind": "background"}]})
        );
        drop(answering);
        assert!(maintenance.take().await.is_ok());
    }

    #[test]
    fn the_reasons_name_working_bots_and_rooms() {
        let snapshot = json!({
            "bots": [{"id": "a", "busy": true, "activity": "waiting-on-you"}, {"id": "b", "busy": false}],
            "groups": [{"id": "g", "busyBotId": "a"}, {"id": "h"}],
        });
        assert_eq!(
            reasons_in(snapshot.as_object().unwrap()),
            [
                json!({"kind": "turn", "botId": "a", "waitingOnPerson": true}),
                json!({"kind": "group", "groupId": "g"})
            ]
        );
    }
}
