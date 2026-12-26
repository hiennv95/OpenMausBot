//! Pausing a bot, a department or every bot, and stopping what bots do now without pausing them (pinned Node
//! server/routes/bot-holds.ts and server/host/bot-holds.ts). Every way work starts already asks `hold_message`, which
//! reads the file this writes.
use super::admin_caller::admitted;
use super::claude_dispatch::Dispatch;
use super::provider_settings::{PauseState, paused_by_person};
use super::writable::ConversationWrites;
use super::{CompanionRead, Workspace, folder};
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::any};
use omb_backend::js_data;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io;

const FILE: &str = "paused-bots.json";
const PAUSE_BODY: usize = 4_096;
const STOP_BODY: usize = 64_000;
const STOP_BOTS: usize = 1_000;
const ID_MAX: usize = 200;
const PAUSE_WANTED: &str =
    "Send kind (bot or department) with id, or kind all, and paused (true or false).";
const STOP_WANTED: &str = "Send all: true, or botIds: the bots whose work to stop.";

#[derive(Clone)]
struct Pause {
    writes: ConversationWrites,
    dispatch: Option<Dispatch>,
}

pub(super) fn router(writes: ConversationWrites, dispatch: Option<Dispatch>) -> Router {
    Router::new()
        .route("/api/paused", any(paused))
        .route("/api/turns/stop", any(stop))
        .with_state(Pause { writes, dispatch })
}

fn error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "error": text }))).into_response()
}

fn no_route(method: &Method, uri: &Uri) -> Response {
    error(
        StatusCode::NOT_FOUND,
        &format!("no route: {method} {}", uri.path()),
    )
}

/// `z.string().trim().min(1).max(200)`
fn id(value: &Value) -> Option<String> {
    let id = js_data::trim(value.as_str()?);
    (!id.is_empty() && id.encode_utf16().count() <= ID_MAX).then(|| id.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Bot(String),
    Department(String),
    All,
}

fn change(body: &Value) -> Option<(Target, bool)> {
    let fields = body.as_object()?;
    let paused = fields.get("paused")?.as_bool()?;
    let target = match (fields.get("kind")?.as_str()?, fields.len()) {
        ("all", 2) => Target::All,
        ("bot", 3) => Target::Bot(id(fields.get("id")?)?),
        ("department", 3) => Target::Department(id(fields.get("id")?)?),
        _ => return None,
    };
    Some((target, paused))
}

#[derive(Debug, PartialEq, Eq)]
enum Stopping {
    All,
    Bots(Vec<String>),
}

fn stopping(body: &Value) -> Option<Stopping> {
    let fields = body.as_object().filter(|fields| fields.len() == 1)?;
    if fields.get("all") == Some(&Value::Bool(true)) {
        return Some(Stopping::All);
    }
    let bots = fields
        .get("botIds")?
        .as_array()
        .filter(|bots| (1..=STOP_BOTS).contains(&bots.len()))?;
    let mut seen = HashSet::new();
    let mut named = bots.iter().map(id).collect::<Option<Vec<_>>>()?;
    named.retain(|bot| seen.insert(bot.clone()));
    Some(Stopping::Bots(named))
}

/// The file as Node writes it, two spaces deep.
fn file_text(state: &PauseState) -> String {
    let mut file = Map::from_iter([("v".to_owned(), json!(1))]);
    if let Value::Object(fields) = json!(state) {
        file.extend(fields);
    }
    let text = serde_json::to_string_pretty(&Value::Object(file)).expect("plain JSON");
    format!("{text}\n")
}

fn save(root: &std::fs::File, state: &PauseState) -> io::Result<()> {
    folder::write_private_atomic(root, FILE, ".paused-bots-", file_text(state).as_bytes())
}

/// A deleted bot leaves the list of paused ones.
pub(super) fn forget(lease: &WorkspaceLease, workspace: &Workspace, bot: &str) -> io::Result<()> {
    let mut state = read(lease)?;
    if state.set_bot(bot, false) {
        let root = lease.open_root()?;
        save(&root, &state)?;
        workspace.publish_provider_refresh(&root);
    }
    Ok(())
}

fn bots(writes: &ConversationWrites) -> Vec<Value> {
    let state = writes.app.workspace.state.lock().expect("workspace lock");
    state.snapshot["bots"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn held(state: &PauseState, bots: &[Value]) -> Vec<String> {
    let lookup = state.lookup();
    bots.iter()
        .filter(|bot| lookup.reason(bot).is_some())
        .filter_map(|bot| bot["id"].as_str().map(str::to_owned))
        .collect()
}

fn shown(state: &PauseState, held: &[String]) -> Value {
    let mut shown = json!(state);
    shown["heldBots"] = json!(held);
    shown
}

fn read(lease: &WorkspaceLease) -> io::Result<PauseState> {
    lease.ensure_current()?;
    paused_by_person(&lease.open_root()?)
        .ok_or_else(|| io::Error::other("could not read bot pause state"))
}

fn unreadable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Bot pause state could not be read or saved",
    )
}

async fn body(body: Body, limit: usize) -> Value {
    match to_bytes(body, limit).await {
        Ok(bytes) => omb_backend::json_input::from_slice(&bytes).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

impl Pause {
    fn exists(&self, target: &Target) -> bool {
        let state = self
            .writes
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock");
        match target {
            Target::All => true,
            Target::Bot(id) => state.snapshot["bots"]
                .as_array()
                .is_some_and(|bots| bots.iter().any(|bot| bot["id"] == id.as_str())),
            Target::Department(name) => state.snapshot["sections"]
                .as_array()
                .is_some_and(|sections| sections.iter().any(|section| section == name.as_str())),
        }
    }

    /// How many conversations of these bots it stopped.
    async fn stop(&self, ids: &[String]) -> usize {
        let Some(dispatch) = &self.dispatch else {
            return 0;
        };
        let bots = bots(&self.writes);
        let mut stopped = 0;
        for bot in bots
            .iter()
            .filter(|bot| ids.iter().any(|id| bot["id"] == id.as_str()))
        {
            let Some(id) = bot["id"].as_str() else {
                continue;
            };
            let threads: Vec<&str> = bot["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|task| task["threadId"].as_str())
                .collect();
            for thread in threads {
                if dispatch.stop_for_person(&self.writes, id, thread).await {
                    stopped += 1;
                }
            }
        }
        stopped
    }

    async fn set(&self, target: Target, paused: bool) -> Response {
        let saved = {
            let lease = self.writes.writable.lease.lock().await;
            if !self.exists(&target) {
                return error(
                    StatusCode::NOT_FOUND,
                    match target {
                        Target::Bot(_) => "No such bot.",
                        _ => "No such department.",
                    },
                );
            }
            let bots = bots(&self.writes);
            read(&lease).and_then(|mut state| {
                let before = held(&state, &bots);
                match &target {
                    Target::Bot(id) => {
                        state.set_bot(id, paused);
                    }
                    Target::Department(name) => state.set_department(name, paused),
                    Target::All => state.set_all(paused),
                }
                let root = lease.open_root()?;
                save(&root, &state)?;
                self.writes.app.workspace.publish_provider_refresh(&root);
                let now = held(&state, &bots);
                let newly: Vec<String> = now
                    .iter()
                    .filter(|bot| !before.contains(bot))
                    .cloned()
                    .collect();
                Ok((state, now, newly))
            })
        };
        let (state, held, newly) = match saved {
            Ok(saved) => saved,
            Err(cause) => {
                eprintln!("bot pause state could not be saved: {cause}");
                return unreadable();
            }
        };
        let stopped = if paused { self.stop(&newly).await } else { 0 };
        let mut answer = shown(&state, &held);
        answer["stopped"] = json!(stopped);
        Json(answer).into_response()
    }
}

async fn paused(
    State(pause): State<Pause>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Body,
) -> Response {
    let caller = match admitted(&pause.writes.app.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refused) => return *refused,
    };
    let answered = match method {
        Method::GET => {
            let lease = pause.writes.writable.lease.lock().await;
            match read(&lease) {
                Ok(state) => {
                    let held = held(&state, &bots(&pause.writes));
                    Json(shown(&state, &held)).into_response()
                }
                Err(_) => unreadable(),
            }
        }
        Method::POST => match change(&body(request, PAUSE_BODY).await) {
            Some((target, paused)) => pause.set(target, paused).await,
            None => error(StatusCode::BAD_REQUEST, PAUSE_WANTED),
        },
        _ => no_route(&method, &uri),
    };
    caller.respond(answered)
}

async fn stop(
    State(pause): State<Pause>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    request: Body,
) -> Response {
    let caller = match admitted(&pause.writes.app.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refused) => return *refused,
    };
    if method != Method::POST {
        return caller.respond(no_route(&method, &uri));
    }
    let Some(asked) = stopping(&body(request, STOP_BODY).await) else {
        return caller.respond(error(StatusCode::BAD_REQUEST, STOP_WANTED));
    };
    let known: Vec<String> = bots(&pause.writes)
        .iter()
        .filter_map(|bot| bot["id"].as_str().map(str::to_owned))
        .collect();
    let ids = match asked {
        Stopping::All => known.clone(),
        Stopping::Bots(ids) => ids,
    };
    let missing: Vec<&String> = ids.iter().filter(|id| !known.contains(id)).collect();
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|id| id.as_str()).collect();
        let refused = (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": format!("No such bot: {}.", names.join(", ")), "missing": missing,
            })),
        );
        return caller.respond(refused.into_response());
    }
    let stopped = pause.stop(&ids).await;
    caller.respond(Json(json!({ "botIds": ids, "stopped": stopped })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nodes_bodies_are_taken() {
        assert_eq!(
            change(&json!({ "kind": "bot", "id": " b ", "paused": true })),
            Some((Target::Bot("b".into()), true))
        );
        assert_eq!(
            change(&json!({ "kind": "all", "paused": false })),
            Some((Target::All, false))
        );
        for bad in [
            json!({ "kind": "all", "id": "b", "paused": true }),
            json!({ "kind": "bot", "paused": true }),
            json!({ "kind": "bot", "id": " ", "paused": true }),
            json!({ "kind": "room", "id": "r", "paused": true }),
            json!({ "kind": "bot", "id": "b", "paused": "yes" }),
            json!(null),
        ] {
            assert_eq!(change(&bad), None, "{bad}");
        }
        assert_eq!(stopping(&json!({ "all": true })), Some(Stopping::All));
        assert_eq!(
            stopping(&json!({ "botIds": ["a", "b", " a"] })),
            Some(Stopping::Bots(vec!["a".into(), "b".into()]))
        );
        for bad in [
            json!({ "all": false }),
            json!({ "botIds": [] }),
            json!({ "botIds": [1] }),
            json!({ "all": true, "botIds": ["a"] }),
        ] {
            assert_eq!(stopping(&bad), None, "{bad}");
        }
    }

    #[test]
    fn forgetting_a_deleted_bot_refreshes_the_remaining_holds_once() {
        let dir = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        let workspace = Workspace::from_fixture(super::super::Fixture {
            epoch: "pause".into(),
            snapshot: Map::from_iter([("bots".into(), json!([{"id":"other","section":"Ops"}]))]),
        });
        let mut paused = PauseState::default();
        paused.set_bot("gone", true);
        paused.set_department("Ops", true);
        save(&lease.open_root().unwrap(), &paused).unwrap();

        forget(&lease, &workspace, "gone").unwrap();
        forget(&lease, &workspace, "gone").unwrap();

        let saved = json!(read(&lease).unwrap());
        assert_eq!(saved, json!({"bots": [], "departments": ["Ops"]}));
        let state = workspace.state.lock().unwrap();
        let mut frames = state.replay.after(0);
        let frame = frames.next().unwrap();
        assert_eq!(frame.kind, "config");
        let status: Value = serde_json::from_str(frame.json.as_deref().unwrap()).unwrap();
        assert_eq!(status["pausedByPerson"], saved);
        assert_eq!(status["heldBots"], json!(["other"]));
        assert!(frames.next().is_none());
    }

    #[test]
    fn ending_an_all_bots_pause_keeps_the_ones_paused_by_name() {
        let bots = [
            json!({ "id": "a" }),
            json!({ "id": "b", "section": "Ops" }),
            json!({ "id": "c" }),
        ];
        let mut state = PauseState::default();
        state.set_bot("a", true);
        state.set_bot("a", true);
        state.set_department(" Ops ", true);
        assert_eq!(held(&state, &bots), ["a", "b"]);
        state.set_all(true);
        assert_eq!(held(&state, &bots), ["a", "b", "c"]);
        assert_eq!(
            file_text(&state),
            "{\n  \"v\": 1,\n  \"bots\": [\n    \"a\"\n  ],\n  \"departments\": [\n    \"Ops\"\n  ],\n  \"all\": true\n}\n"
        );
        state.set_all(false);
        state.set_bot("a", false);
        assert_eq!(held(&state, &bots), ["b"]);
        assert_eq!(shown(&state, &[])["all"], Value::Null);
    }
}
