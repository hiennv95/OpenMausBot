use super::provider_startup::CodexLogins;
use super::{CompanionRead, ReadGrant, Workspace, config_audience, folder, workspace_grant};
use crate::desktop::Desktop;
use crate::protocol::{BANNER_RECORD, banner_summary, parse_banner_record};
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header::CACHE_CONTROL};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use omb_backend::engine::provider_fleet::{ProviderFleet, provider_fleet};
use omb_backend::engine::provider_view::{describe_instances, member_instances};
use omb_backend::js_data::trim;
use omb_backend::settings_status::owner_settings_fields;
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
struct Settings {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
    logins: Arc<CodexLogins>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    workspace: Option<Arc<Workspace>>,
    logins: Arc<CodexLogins>,
) -> Router {
    routes()
        .route("/api/config", get(mobile_config))
        .route("/api/instances", get(instances))
        .with_state(Settings {
            desktop,
            lease,
            workspace,
            logins,
        })
}

#[cfg(feature = "contract-fixture")]
pub(super) fn hidden_router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    routes().with_state(Settings {
        desktop,
        lease,
        workspace: None,
        logins: Arc::default(),
    })
}

fn routes() -> Router<Settings> {
    Router::new().route("/api/instances/hidden", get(hidden))
}

async fn mobile_config(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
) -> Response {
    if method != Method::GET {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} /api/config")})),
        )
            .into_response();
    }
    let grant = match workspace_grant(&settings.desktop, &headers, false, companion) {
        Ok(ReadGrant::Owner) if settings.desktop.authorize_write(&headers).is_err() => {
            return StatusCode::FORBIDDEN.into_response();
        }
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if let ReadGrant::Session(session) = &grant
        && let Err(refusal) = session.require_client()
    {
        return *refusal;
    }
    let config = {
        let lease = settings.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .ok()
            .and_then(|root| read_owner_status(&root, settings.workspace.as_deref()))
            .and_then(|status| {
                if grant.member() || grant.companion() {
                    config_audience::redact_client_status(status)
                } else {
                    Some(status)
                }
            })
    };
    let mut response = grant.response(match config {
        Some(status) => Json(status).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Settings could not be read"})),
        )
            .into_response(),
    });
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn banner_status(root: &File) -> Value {
    const MAX_BANNER_RECORD_BYTES: usize = 4096;
    folder::read(root, BANNER_RECORD, MAX_BANNER_RECORD_BYTES)
        .ok()
        .and_then(|bytes| parse_banner_record(&bytes))
        .map_or(Value::Null, |banner| banner_summary(&banner))
}

pub(super) fn read_owner_status(root: &File, workspace: Option<&Workspace>) -> Option<Value> {
    owner_status(&read_config(root).ok()?, root, workspace)
}

#[derive(Default, Serialize)]
pub(super) struct PauseState {
    bots: Vec<String>,
    departments: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    all: Option<bool>,
}

pub(super) enum HoldReason {
    All,
    Bot,
    Department,
}

pub(super) struct PauseLookup<'a> {
    all: bool,
    bots: HashSet<&'a str>,
    departments: HashSet<&'a str>,
}

impl PauseLookup<'_> {
    pub(super) fn reason(&self, bot: &Value) -> Option<HoldReason> {
        let id = bot["id"].as_str()?;
        let department = trim(bot["section"].as_str().unwrap_or_default());
        if self.all {
            Some(HoldReason::All)
        } else if self.bots.contains(id) {
            Some(HoldReason::Bot)
        } else if !department.is_empty() && self.departments.contains(department) {
            Some(HoldReason::Department)
        } else {
            None
        }
    }
}

/// Whether the list changed.
fn named(list: &mut Vec<String>, id: &str, paused: bool) -> bool {
    let before = list.len();
    if !paused {
        list.retain(|kept| kept != id);
    } else if !list.iter().any(|kept| kept == id) {
        list.push(id.to_owned());
    }
    list.len() != before
}

impl PauseState {
    pub(super) fn set_bot(&mut self, id: &str, paused: bool) -> bool {
        named(&mut self.bots, id, paused)
    }

    pub(super) fn set_department(&mut self, name: &str, paused: bool) {
        named(&mut self.departments, trim(name), paused);
    }

    /// Ending it leaves the bots and departments named above paused.
    pub(super) fn set_all(&mut self, paused: bool) {
        self.all = paused.then_some(true);
    }

    pub(super) fn lookup(&self) -> PauseLookup<'_> {
        PauseLookup {
            all: self.all == Some(true),
            bots: self.bots.iter().map(String::as_str).collect(),
            departments: self.departments.iter().map(String::as_str).collect(),
        }
    }
}

pub(super) fn paused_by_person(root: &File) -> Option<PauseState> {
    let state = match folder::read(root, "paused-bots.json", MAX_CONFIG_BYTES) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(_) => return None,
    };
    Some(parse_pause_state(&state))
}

fn parse_pause_state(state: &Value) -> PauseState {
    let list = |field: &str| {
        let mut seen = HashSet::new();
        state[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|id| !id.is_empty() && id.encode_utf16().take(201).count() <= 200)
            .filter(|id| seen.insert(*id))
            .map(str::to_owned)
            .collect()
    };
    PauseState {
        bots: list("bots"),
        departments: list("departments"),
        all: (state["all"] == true).then_some(true),
    }
}

fn held_bots(paused: &PauseState, workspace: Option<&Workspace>) -> Value {
    let Some(workspace) = workspace else {
        return json!([]);
    };
    let lookup = paused.lookup();
    if !lookup.all && lookup.bots.is_empty() && lookup.departments.is_empty() {
        return json!([]);
    }
    let state = workspace.state.lock().expect("workspace lock");
    let held: Vec<_> = state.snapshot["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|bot| lookup.reason(bot).is_some())
        .filter_map(|bot| bot["id"].as_str())
        .collect();
    json!(held)
}

#[cfg(test)]
#[test]
fn held_bots_resolves_selections_in_roster_order() {
    let workspace = Workspace::from_fixture(super::Fixture {
        epoch: "pause".into(),
        snapshot: serde_json::Map::from_iter([(
            "bots".into(),
            json!([
                { "id": "department", "section": " Ops\u{a0}" },
                { "id": "named", "section": "ops" },
                { "id": "unassigned" },
                { "id": "different-case", "section": "ops" },
            ]),
        )]),
    });
    let paused =
        parse_pause_state(&json!({ "bots": ["named", "removed"], "departments": ["Ops"] }));
    assert_eq!(
        held_bots(&paused, Some(&workspace)),
        json!(["department", "named"])
    );
}

fn fleet_available() -> bool {
    let socket = std::env::var("OMB_FLEET_SOCKET").unwrap_or_default();
    let socket = trim(&socket);
    std::path::Path::new(if socket.is_empty() {
        "/run/openmausbot/fleet.sock"
    } else {
        socket
    })
    .exists()
}

fn owner_status(bytes: &[u8], root: &File, workspace: Option<&Workspace>) -> Option<Value> {
    let document = if bytes.is_empty() {
        "{}"
    } else {
        std::str::from_utf8(bytes).ok()?
    };
    let mut fields = owner_settings_fields(document, |name| std::env::var(name).ok()).ok()?;
    fields.insert("cloudStarter".into(), json!(false));
    fields.insert("waitingForRoom".into(), json!(false));
    fields.insert("pausedBots".into(), json!([]));
    fields.insert("fleet".into(), json!({"available": fleet_available()}));
    fields.insert(
        "toolGroups".into(),
        if cfg!(feature = "data") {
            json!(["data", "pages"])
        } else {
            json!(["pages"])
        },
    );
    // Only a company runtime sets a policy, and this backend has none.
    fields.insert("managedPolicy".into(), Value::Null);
    fields.insert(
        "browserEngine".into(),
        json!({
            "kind": "unavailable",
            "reason": "the Rust backend has no browser tools yet",
            "installable": false,
            "myChrome": false,
            "engine": "agent-browser",
        }),
    );
    let paused = paused_by_person(root)?;
    fields.insert("heldBots".into(), held_bots(&paused, workspace));
    fields.insert("pausedByPerson".into(), json!(paused));
    fields.insert("edition".into(), json!({"edition": "oss", "features": []}));
    fields.insert(
        "membership".into(),
        json!({"authority": "local", "pairingCodes": true}),
    );
    fields.insert("xResearch".into(), json!({"included": false}));
    fields.insert("workspaceBanner".into(), banner_status(root));
    Some(Value::Object(fields))
}

async fn instances(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
    RawQuery(query): RawQuery,
) -> Response {
    let grant = match workspace_grant(&settings.desktop, &headers, false, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return grant.response(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("no route: {method} /api/instances")})),
            )
                .into_response(),
        );
    }
    let owner =
        matches!(grant, ReadGrant::Owner) && settings.desktop.authorize_write(&headers).is_ok();
    let can_refresh = owner || (matches!(grant, ReadGrant::Session(_)) && !grant.member());
    let fresh = can_refresh
        && url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
            .find(|(key, _)| key == "fresh")
            .is_some_and(|(_, value)| value == "1");
    if fresh && !settings.logins.refresh().await {
        return grant.response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "Provider status refresh did not finish"})),
            )
                .into_response(),
        );
    }
    let claude_sign_in = if owner
        && !matches!(
            std::env::var("OMB_CLOUD_ROLE").as_deref(),
            Ok("home" | "team")
        )
        && std::env::var("OMB_CLAUDE_SIGN_IN").as_deref() != Ok("in-app")
    {
        "terminal"
    } else {
        "in-app"
    };
    let catalog = {
        let lease = settings.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| {
                let fleet = provider_fleet(&read_config(&root)?)?;
                let official = fleet
                    .allows_anonymous_codex_catalog()
                    .then(|| super::provider_startup::official_catalog(&root, lease.directory()))
                    .flatten();
                let mut rows = describe_instances(&root, &fleet, official.as_ref());
                settings
                    .logins
                    .project(&fleet, lease.directory(), &mut rows);
                Ok(rows)
            })
    };
    let catalog = match catalog {
        Ok(mut rows) => {
            for row in &mut rows {
                let unchecked = row
                    .get("driverKind")
                    .is_some_and(|kind| kind == "claudeAgent")
                    && row.get("snapshot").is_some_and(|snapshot| {
                        snapshot["reason"] == "Engine status has not been checked"
                    });
                if unchecked {
                    let cli = row
                        .get("cli")
                        .or(row.get("cliDefault"))
                        .and_then(Value::as_str)
                        .unwrap_or("claude")
                        .to_owned();
                    row.insert(
                        "snapshot".into(),
                        super::engine_fill::claude_snapshot(&cli, fresh).await,
                    );
                }
            }
            Ok(rows)
        }
        error => error,
    };
    let response = match catalog {
        Ok(instances) => {
            let instances = if grant.member() {
                member_instances(&instances)
            } else {
                instances
            };
            Json(json!({ "instances": instances, "claudeSignIn": claude_sign_in })).into_response()
        }
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Provider settings could not be read"})),
        )
            .into_response(),
    };
    grant.response(response)
}

async fn hidden(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
) -> Response {
    let grant = match workspace_grant(&settings.desktop, &headers, true, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} /api/instances/hidden")})),
        )
            .into_response();
    }
    let instances = {
        let lease = settings.lease.lock().await;
        lease
            .ensure_current()
            .and_then(|()| lease.open_root())
            .and_then(|root| load(&root))
    };
    grant.response(match instances {
        Ok(instances) => Json(json!({ "instances": instances })).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Provider settings could not be read"})),
        )
            .into_response(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HiddenInstance {
    instance_id: String,
    driver_kind: String,
    display_name: String,
}

fn load(directory: &File) -> io::Result<Vec<HiddenInstance>> {
    let bytes = read_config(directory)?;
    Ok(provider_fleet(&bytes)
        .map(|fleet| fleet.instances)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry.hidden)
        .map(|entry| HiddenInstance {
            instance_id: entry.id,
            driver_kind: entry.driver,
            display_name: entry.display_name,
        })
        .collect())
}

/// Whether an engine could take a turn now, as `thread-model.ts` reads its snapshot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reach {
    Ready,
    SignedOut,
    Down,
    /// Its driver is not one whose availability this backend can establish.
    Unknown,
}

pub(super) async fn reach(
    lease: &WorkspaceLease,
    instance: &str,
) -> io::Result<(Reach, Option<String>)> {
    let root = lease.open_root()?;
    let fleet = provider_fleet(&read_config(&root)?)?;
    let Some(entry) = fleet.instances.iter().find(|entry| entry.id == instance) else {
        return Ok((Reach::Down, None));
    };
    let driver = Some(entry.driver.clone());
    if !entry.enabled {
        return Ok((Reach::Down, driver));
    }
    if entry.driver != "claudeAgent" {
        return Ok((Reach::Unknown, driver));
    }
    let Some(row) = describe_instances(&root, &fleet, None)
        .into_iter()
        .find(|row| row.get("instanceId").is_some_and(|id| id == instance))
    else {
        return Ok((Reach::Unknown, driver));
    };
    let mut snapshot = row["snapshot"].clone();
    if snapshot["reason"] == "Engine status has not been checked" {
        let cli = ["cli", "cliDefault"]
            .iter()
            .find_map(|key| row.get(*key).and_then(Value::as_str))
            .unwrap_or("claude");
        snapshot = super::engine_fill::claude_snapshot(cli, false).await;
    }
    let reach = if snapshot["state"] != "available" || snapshot["unverified"] == true {
        Reach::Down
    } else if row.get("access").is_none_or(|access| access != "custom")
        && snapshot["authenticated"] == false
    {
        Reach::SignedOut
    } else {
        Reach::Ready
    };
    Ok((reach, driver))
}

pub(super) fn read_config(directory: &File) -> io::Result<Vec<u8>> {
    let mut bytes = match folder::read(directory, "config.json", MAX_CONFIG_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    Ok(bytes)
}

pub(super) fn has_native_codex(directory: &File) -> bool {
    read_config(directory)
        .ok()
        .and_then(|bytes| provider_fleet(&bytes).ok())
        .as_ref()
        .is_some_and(ProviderFleet::allows_anonymous_codex_catalog)
}
