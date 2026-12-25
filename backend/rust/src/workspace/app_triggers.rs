//! App-event automations (pinned Node server/app-trigger-host.ts and app-triggers.ts) on a backend with no
//! connected-apps service: what Node saved is listed, changed and deleted, nothing new can watch an app, and no copy
//! on the service is ever told. A change that would need the service, or a queued run it would cancel, is refused
//! before anything is written.
use super::admin_caller::{Caller, admitted};
use super::read_grant::Visibility;
use super::{CompanionRead, folder, webhooks::roster};
use crate::desktop::Desktop;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::any};
use omb_backend::routines::store::ROUTINES_FILE;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;

const FILE: &str = "app-triggers.json";
const EVENTS_FILE: &str = "app-triggers-events.json";
const FILE_MAX: usize = 16 * 1024 * 1024;
const BODY_MAX: usize = 1_000_000;
const NAME_MAX: usize = 80;
const PROMPT_MAX: usize = 20_000;
const MAX_ATTEMPTS: usize = 2_000;
const MAX_DELETED: usize = 50;
const RESTORE_WINDOW_MS: u64 = 7 * 24 * 60 * 60_000;
const NO_AUTOMATION: &str = "no such automation";
const UNREADABLE: &str =
    "Saved app automations could not be read. Repair app-triggers.json before changing them.";
const NO_ACCESS: &str = "The connected-apps service is not set up on this computer";
const NOT_HERE: &str =
    "This backend cannot reach the connected-apps service, so nothing was changed.";

#[derive(Clone)]
struct Triggers {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/app-triggers", any(collection))
        .route("/api/app-triggers/{id}", any(one))
        .route("/api/app-triggers/{id}/test", any(test))
        .with_state(Triggers { desktop, lease })
}

type Answer = (StatusCode, Value);

fn refusal(status: StatusCode, message: &str) -> Answer {
    (status, json!({ "error": message }))
}

fn not_found() -> Answer {
    refusal(StatusCode::NOT_FOUND, "not found")
}

fn respond(caller: &Caller, (status, body): Answer) -> Response {
    caller.respond((status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

/// Why app events cannot work here, as Node's `service()` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    SelfHosted,
    Off,
    Unavailable,
}

impl Why {
    fn of(own_key: bool, broker_off: bool) -> Self {
        if own_key {
            Self::SelfHosted
        } else if broker_off {
            Self::Off
        } else {
            Self::Unavailable
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::SelfHosted => "self-hosted",
            Self::Off => "off",
            Self::Unavailable => "unavailable",
        }
    }

    fn catalog(self) -> &'static str {
        match self {
            Self::SelfHosted => {
                "App events need OpenMausBot's connected apps. This server uses its own Composio key, so a bot cannot watch apps here yet: use a schedule that checks the app, or a webhook."
            }
            _ => "Connected apps are not set up here, so a bot cannot watch apps yet.",
        }
    }

    fn change(self) -> &'static str {
        match self {
            Self::SelfHosted => {
                "App events need OpenMausBot's connected apps. This server uses its own Composio key, so it cannot watch apps yet: use a schedule that checks the app, or a webhook."
            }
            _ => "Connected apps are not set up here, so app events are unavailable.",
        }
    }
}

fn read_json(lease: &WorkspaceLease, name: &str) -> io::Result<Option<Result<Value, ()>>> {
    match folder::read(&lease.open_root()?, name, FILE_MAX) {
        Ok(bytes) => Ok(Some(
            omb_backend::json_input::from_slice::<Value>(&bytes).map_err(drop),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The store as Node's manager holds it. `routed`: automations that run code live in a second file, which this backend
/// does not write.
#[derive(Default)]
struct Store {
    file: Map<String, Value>,
    unreadable: bool,
    routed: bool,
}

fn text(row: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| row[*key].is_string())
}

fn stored(row: &Value) -> bool {
    let filled = |key: &str| row[key].as_str().is_some_and(|value| !value.is_empty());
    ["id", "botId", "app", "event", "accountId"]
        .iter()
        .all(|key| filled(key))
        && text(row, &["name", "prompt", "appName", "eventName"])
        && matches!(row["runOn"].as_str(), Some("maus" | "cloud"))
        && matches!(row["delivery"].as_str(), Some("instant" | "poll"))
        && matches!(
            row["remote"]["state"].as_str(),
            Some("active" | "pending" | "error")
        )
        && row["enabled"].is_boolean()
        && row["config"].is_object()
        && ["received", "filtered"]
            .iter()
            .all(|key| row[*key].is_u64())
        && ["createdAt", "updatedAt"]
            .iter()
            .all(|key| row[*key].is_number())
}

fn attempt(row: &Value) -> bool {
    text(row, &["id", "triggerId", "eventId", "outcome"]) && row["at"].is_number()
}

impl Store {
    fn parse(file: Value) -> Option<Map<String, Value>> {
        let Value::Object(mut file) = file else {
            return None;
        };
        let rows =
            |file: &Map<String, Value>, key: &str| file.get(key).and_then(Value::as_array).cloned();
        let triggers = rows(&file, "triggers")?;
        let attempts = match file.get("attempts") {
            None => Vec::new(),
            Some(_) => rows(&file, "attempts")?,
        };
        let deleted = match file.get("deleted") {
            None => Vec::new(),
            Some(_) => rows(&file, "deleted")?,
        };
        let sound = file.get("version") == Some(&json!(1))
            && file.get("pollerId").is_some_and(Value::is_string)
            && file.get("cursor").is_some_and(Value::is_u64)
            && triggers.iter().all(stored)
            && attempts.iter().all(attempt)
            && deleted
                .iter()
                .all(|row| row["at"].is_number() && stored(&row["trigger"]));
        if !sound {
            return None;
        }
        file.insert("attempts".into(), Value::Array(attempts));
        file.insert("deleted".into(), Value::Array(deleted));
        Some(file)
    }

    fn read(lease: &WorkspaceLease) -> io::Result<Self> {
        let Some(main) = read_json(lease, FILE)? else {
            return Ok(Self::default());
        };
        let unreadable = Self {
            unreadable: true,
            ..Self::default()
        };
        let Some(mut file) = main.ok().and_then(Self::parse) else {
            return Ok(unreadable);
        };
        let Some(side) = read_json(lease, EVENTS_FILE)? else {
            return Ok(Self {
                file,
                ..Self::default()
            });
        };
        let routed = side
            .ok()
            .filter(|side| side["version"] == 1)
            .and_then(|side| side["triggers"].as_array().cloned())
            .filter(|rows| {
                rows.iter()
                    .all(|row| stored(row) && row["automationId"].is_string())
            });
        let Some(routed) = routed else {
            return Ok(unreadable);
        };
        if let Some(rows) = file.get_mut("triggers").and_then(Value::as_array_mut) {
            rows.extend(routed);
        }
        Ok(Self {
            file,
            unreadable: false,
            routed: true,
        })
    }

    fn rows(&self, key: &str) -> &[Value] {
        self.file
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn find(&self, id: &str) -> Option<&Value> {
        self.rows("triggers").iter().find(|row| row["id"] == id)
    }

    fn save(&self, lease: &WorkspaceLease) -> io::Result<()> {
        folder::write_private_atomic(
            &lease.open_root()?,
            FILE,
            ".app-triggers.json.",
            omb_backend::webhooks::js_json::pretty(&Value::Object(self.file.clone())).as_bytes(),
        )
    }
}

fn shown(trigger: &Value) -> Value {
    let mut trigger = trigger.clone();
    if let Some(fields) = trigger.as_object_mut() {
        fields.shift_remove("drops");
    }
    trigger
}

fn snapshot(store: &Store, why: Why, visible: Option<&Visibility>) -> Value {
    let triggers: Vec<Value> = store
        .rows("triggers")
        .iter()
        .filter(|row| {
            visible.is_none_or(|visible| row["botId"].as_str().is_some_and(|id| visible.bot(id)))
        })
        .map(shown)
        .collect();
    let all = store.rows("attempts");
    let attempts: Vec<&Value> = all[all.len().saturating_sub(MAX_ATTEMPTS)..]
        .iter()
        .filter(|row| {
            triggers
                .iter()
                .any(|trigger| trigger["id"] == row["triggerId"])
        })
        .collect();
    json!({
        "triggers": triggers, "attempts": attempts,
        "service": { "available": false, "reason": why.word() },
    })
}

fn app_label(slug: &str) -> String {
    match slug {
        "googlecalendar" => "Google Calendar".into(),
        "googlesheets" => "Google Sheets".into(),
        "github" => "GitHub".into(),
        "hubspot" => "HubSpot".into(),
        _ => slug
            .split(['-', '_'])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut letters = part.chars();
                letters
                    .next()
                    .map(|first| first.to_uppercase().chain(letters).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn may_watch(bot: &Value, app: &str) -> bool {
    bot["composio"] != false
        && bot
            .get("connectorTools")
            .is_none_or(|tools| tools.get(app).is_some())
        && bot
            .get("connectorScopes")
            .is_none_or(|scopes| scopes["apps"].get(app).is_some())
}

fn utf16_prefix(text: &str, units: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(units).collect();
    String::from_utf16_lossy(&units)
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// The fields of `body` Node reads as a change, applied to `trigger`; whether Node would also tell the service.
fn change(
    trigger: &mut Map<String, Value>,
    body: &Value,
    now: u64,
    chooses: impl Fn(&str) -> bool,
) -> Result<bool, Answer> {
    let bad = |message: &str| refusal(StatusCode::BAD_REQUEST, message);
    let name = match body["name"].as_str() {
        None => None,
        Some(name) => {
            let name = utf16_prefix(omb_backend::js_data::trim(name), NAME_MAX);
            if name.is_empty() {
                return Err(bad("An automation needs a name."));
            }
            Some(name)
        }
    };
    let prompt = body["prompt"].as_str().map(omb_backend::js_data::trim);
    if prompt.is_some_and(|prompt| prompt.encode_utf16().count() > PROMPT_MAX) {
        return Err(bad("Instructions can be at most 20000 characters."));
    }
    let preferred = body.get("preferredThreadId");
    if let Some(thread) = preferred
        .and_then(Value::as_str)
        .filter(|thread| !thread.is_empty())
        && !chooses(thread)
    {
        return Err(bad(
            "Choose an available conversation belonging to this bot",
        ));
    }
    let mut told = false;
    match preferred {
        Some(Value::String(thread)) => {
            if !thread.is_empty() {
                trigger.insert("preferredThreadId".into(), json!(thread));
            }
        }
        Some(Value::Null) => {
            trigger.shift_remove("preferredThreadId");
        }
        _ => {}
    }
    if let Some(name) = name {
        trigger.insert("name".into(), json!(name));
        told = true;
    }
    if let Some(prompt) = prompt {
        trigger.insert("prompt".into(), json!(prompt));
        told = true;
    }
    if let Some(run_on @ ("maus" | "cloud")) = body["runOn"].as_str() {
        trigger.insert("runOn".into(), json!(run_on));
        told = true;
    }
    if let Some(enabled) = body["enabled"].as_bool() {
        trigger.insert("enabled".into(), json!(enabled));
        told = true;
    }
    match body["sameConversation"].as_bool() {
        Some(true) => {
            trigger.insert("sameConversation".into(), json!(true));
            told = true;
        }
        Some(false) => {
            trigger.shift_remove("sameConversation");
            told = true;
        }
        None => {}
    }
    trigger.insert("updatedAt".into(), json!(now));
    Ok(told)
}

fn reconfigures(body: &Value) -> bool {
    body.get("filter")
        .is_some_and(|filter| filter.is_null() || filter.is_object() || filter.is_array())
        || body
            .get("config")
            .is_some_and(|config| config.is_object() || config.is_array())
}

/// Whether a queued run names this automation. Node would cancel it; this backend starts none and cancels none.
fn run_waits(lease: &WorkspaceLease, id: &str) -> io::Result<bool> {
    Ok(match read_json(lease, ROUTINES_FILE)? {
        None => false,
        Some(Err(())) => true,
        Some(Ok(file)) => file["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|run| run["status"] == "queued" && run.to_string().contains(id)),
    })
}

fn chooses(roster: &Map<String, Value>, bot: &str, thread: &str) -> bool {
    roster["bots"].as_array().into_iter().flatten().any(|one| {
        one["id"] == bot
            && one["hidden"] != true
            && one["tasks"].as_array().into_iter().flatten().any(|task| {
                task["threadId"] == thread
                    && ["routineRunId", "archivedAt", "closedBy"]
                        .iter()
                        .all(|key| !truthy(task.get(*key)))
            })
    })
}

fn now_ms() -> u64 {
    super::now_ms().unwrap_or(0)
}

fn update(lease: &WorkspaceLease, id: &str, body: &Value, why: Why) -> io::Result<Answer> {
    let mut store = Store::read(lease)?;
    if store.unreadable {
        return Ok(refusal(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE));
    }
    let Some(trigger) = store.find(id).cloned() else {
        return Ok(refusal(StatusCode::NOT_FOUND, NO_AUTOMATION));
    };
    if store.routed {
        return Ok(refusal(StatusCode::NOT_IMPLEMENTED, NOT_HERE));
    }
    if reconfigures(body) {
        return Ok(refusal(StatusCode::CONFLICT, why.change()));
    }
    if body["enabled"] == false && run_waits(lease, id)? {
        return Ok(refusal(StatusCode::NOT_IMPLEMENTED, NOT_HERE));
    }
    let roster = roster(lease)?;
    let bot = trigger["botId"].as_str().unwrap_or_default().to_owned();
    let mut fields = trigger.as_object().cloned().unwrap_or_default();
    let told = match change(&mut fields, body, now_ms(), |thread| {
        chooses(&roster, &bot, thread)
    }) {
        Ok(told) => told,
        Err(answer) => return Ok(answer),
    };
    let copied = fields["remote"]["triggerId"]
        .as_str()
        .is_some_and(|id| !id.is_empty());
    if told && copied && why == Why::Unavailable {
        fields["remote"]["state"] = json!("pending");
        fields["remote"]["error"] = json!(NO_ACCESS);
    }
    let changed = Value::Object(fields);
    if let Some(row) = store
        .file
        .get_mut("triggers")
        .and_then(Value::as_array_mut)
        .and_then(|rows| rows.iter_mut().find(|row| row["id"] == id))
    {
        *row = changed.clone();
    }
    store.save(lease)?;
    Ok((StatusCode::OK, json!({ "trigger": shown(&changed) })))
}

fn remove(lease: &WorkspaceLease, id: &str) -> io::Result<Answer> {
    let mut store = Store::read(lease)?;
    if store.unreadable {
        return Ok(refusal(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE));
    }
    let Some(trigger) = store.find(id).cloned() else {
        return Ok(refusal(StatusCode::NOT_FOUND, NO_AUTOMATION));
    };
    if store.routed || run_waits(lease, id)? {
        return Ok(refusal(StatusCode::NOT_IMPLEMENTED, NOT_HERE));
    }
    let now = now_ms();
    let kept: Vec<Value> = store
        .rows("triggers")
        .iter()
        .filter(|row| row["id"] != id)
        .cloned()
        .collect();
    let mut deleted: Vec<Value> = store
        .rows("deleted")
        .iter()
        .filter(|row| {
            row["at"]
                .as_f64()
                .is_some_and(|at| at >= now.saturating_sub(RESTORE_WINDOW_MS) as f64)
                && row["trigger"]["id"] != id
        })
        .cloned()
        .collect();
    deleted.push(json!({ "at": now, "trigger": trigger }));
    let deleted = deleted.split_off(deleted.len().saturating_sub(MAX_DELETED));
    store.file.insert("triggers".into(), Value::Array(kept));
    store.file.insert("deleted".into(), Value::Array(deleted));
    store.save(lease)?;
    Ok((StatusCode::OK, json!({ "ok": true })))
}

fn create(lease: &WorkspaceLease, body: &Value, why: Why) -> io::Result<Answer> {
    let roster = roster(lease)?;
    let bot = roster["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|bot| bot["id"].is_string() && bot["id"] == body["botId"]);
    let Some(bot) = bot else {
        return Ok(refusal(StatusCode::NOT_FOUND, "no such bot"));
    };
    let app = omb_backend::js_data::trim(body["app"].as_str().unwrap_or_default()).to_lowercase();
    if !may_watch(bot, &app) {
        return Ok(refusal(
            StatusCode::FORBIDDEN,
            &format!(
                "{} has not been given access to {}. Allow it in the bot's Access settings first.",
                bot["name"].as_str().unwrap_or_default(),
                app_label(&app)
            ),
        ));
    }
    if Store::read(lease)?.unreadable {
        return Ok(refusal(StatusCode::SERVICE_UNAVAILABLE, UNREADABLE));
    }
    Ok(refusal(StatusCode::CONFLICT, why.change()))
}

impl Triggers {
    async fn with<T: Send + 'static>(
        &self,
        run: impl FnOnce(&WorkspaceLease, Why) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let lease = self.lease.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            lease.ensure_current()?;
            let config = read_json(&lease, "config.json")?
                .and_then(Result::ok)
                .unwrap_or(Value::Null);
            let own_key = config["composio"]["apiKey"]
                .as_str()
                .is_some_and(|key| !key.trim().is_empty());
            run(&lease, Why::of(own_key, super::connectors::broker_off()))
        })
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
    }
}

fn settled(result: io::Result<Answer>) -> Answer {
    result.unwrap_or_else(|cause| {
        eprintln!("app automations could not be read or saved: {cause}");
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "App automations could not be read or saved",
        )
    })
}

async fn body_json(body: Body) -> Result<Value, Answer> {
    let bytes = to_bytes(body, BODY_MAX)
        .await
        .map_err(|_| refusal(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_slice(&bytes)
        .map_err(|_| refusal(StatusCode::BAD_REQUEST, "invalid JSON body"))
}

async fn collection(
    State(triggers): State<Triggers>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    if method == Method::GET {
        let grant = match super::workspace_grant(&triggers.desktop, &headers, false, companion) {
            Ok(grant) => grant,
            Err(refusal) => return *refusal,
        };
        let viewer = grant.clone();
        let answer = settled(
            triggers
                .with(move |lease, why| {
                    let store = Store::read(lease)?;
                    let visible = if viewer.member() {
                        Some(viewer.visibility(&roster(lease)?))
                    } else {
                        None
                    };
                    Ok((StatusCode::OK, snapshot(&store, why, visible.as_ref())))
                })
                .await,
        );
        return respond(&Caller::Reader(grant), answer);
    }
    let caller = match admitted(&triggers.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    if method != Method::POST {
        return respond(&caller, not_found());
    }
    let answer = match body_json(body).await {
        Err(answer) => answer,
        Ok(body) => settled(
            triggers
                .with(move |lease, why| create(lease, &body, why))
                .await,
        ),
    };
    respond(&caller, answer)
}

async fn one(
    State(triggers): State<Triggers>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let caller = match admitted(&triggers.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let word = id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    let answer = match (&method, id.as_str()) {
        (&Method::GET, "events") => {
            let bot = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
                .find(|(key, _)| key == "botId")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            settled(
                triggers
                    .with(move |lease, why| {
                        let known = roster(lease)?["bots"]
                            .as_array()
                            .is_some_and(|bots| bots.iter().any(|one| one["id"] == bot.as_str()));
                        Ok(if known {
                            (
                                StatusCode::OK,
                                json!({ "apps": [], "notConnected": [], "unavailable": why.catalog() }),
                            )
                        } else {
                            refusal(StatusCode::NOT_FOUND, "no such bot")
                        })
                    })
                    .await,
            )
        }
        (&Method::POST, "sync") => settled(
            triggers
                .with(|lease, why| Ok((StatusCode::OK, snapshot(&Store::read(lease)?, why, None))))
                .await,
        ),
        (&Method::PATCH, _) if word => match body_json(body).await {
            Err(answer) => answer,
            Ok(body) => settled(
                triggers
                    .with(move |lease, why| update(lease, &id, &body, why))
                    .await,
            ),
        },
        (&Method::DELETE, _) if word => {
            settled(triggers.with(move |lease, _| remove(lease, &id)).await)
        }
        _ => not_found(),
    };
    respond(&caller, answer)
}

async fn test(
    State(triggers): State<Triggers>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let caller = match admitted(&triggers.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    if method != Method::POST {
        return respond(&caller, not_found());
    }
    let answer = settled(
        triggers
            .with(move |lease, _| {
                Ok(match Store::read(lease)?.find(&id) {
                    None => refusal(StatusCode::NOT_FOUND, NO_AUTOMATION),
                    Some(_) => refusal(
                        StatusCode::NOT_IMPLEMENTED,
                        "This backend does not run an app automation yet, so no test run was started.",
                    ),
                })
            })
            .await,
    );
    respond(&caller, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(id: &str, bot: &str) -> Value {
        json!({
            "id": id, "name": "Mail", "prompt": "Read it", "botId": bot, "runOn": "maus", "enabled": true,
            "app": "gmail", "appName": "Gmail", "event": "GMAIL_NEW_GMAIL_MESSAGE", "eventName": "New mail",
            "delivery": "poll", "accountId": "a1", "config": {},
            "remote": { "triggerId": "t1", "state": "active" }, "received": 1, "filtered": 0,
            "createdAt": 1, "updatedAt": 1, "drops": { "day": "2026-12-25", "base": {}, "last": {} },
        })
    }

    fn workspace(triggers: Value) -> (tempfile::TempDir, WorkspaceLease) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            json!({ "version": 1, "pollerId": "poller-0001", "cursor": 3, "triggers": triggers })
                .to_string(),
        )
        .unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        (dir, lease)
    }

    #[test]
    fn a_store_node_would_not_read_is_shown_empty_and_never_written() {
        let (dir, lease) = workspace(json!([{ "id": "x" }]));
        let before = std::fs::read(dir.path().join(FILE)).unwrap();
        let store = Store::read(&lease).unwrap();
        assert!(store.unreadable);
        assert_eq!(
            snapshot(&store, Why::Unavailable, None),
            json!({ "triggers": [], "attempts": [], "service": { "available": false, "reason": "unavailable" } })
        );
        assert_eq!(
            remove(&lease, "x").unwrap().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), before);
    }

    #[test]
    fn a_deleted_automation_is_kept_a_week_and_the_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, lease) = workspace(json!([trigger("t-1", "b1"), trigger("t-2", "b1")]));
        assert_eq!(
            remove(&lease, "t-1").unwrap(),
            (StatusCode::OK, json!({ "ok": true }))
        );
        let file: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(file["triggers"].as_array().unwrap().len(), 1);
        assert_eq!(file["deleted"][0]["trigger"], trigger("t-1", "b1"));
        assert_eq!(file["cursor"], 3);
        let mode = std::fs::metadata(dir.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(remove(&lease, "t-1").unwrap().0, StatusCode::NOT_FOUND);
    }

    #[test]
    fn nothing_changes_while_a_run_waits_or_code_routes_exist() {
        let (dir, lease) = workspace(json!([trigger("t-1", "b1")]));
        std::fs::write(
            dir.path().join(ROUTINES_FILE),
            json!({ "version": 1, "routines": [], "runs": [{ "status": "queued", "webhookId": "t-1" }] }).to_string(),
        )
        .unwrap();
        assert_eq!(
            remove(&lease, "t-1").unwrap().0,
            StatusCode::NOT_IMPLEMENTED
        );
        std::fs::remove_file(dir.path().join(ROUTINES_FILE)).unwrap();
        std::fs::write(
            dir.path().join(EVENTS_FILE),
            json!({ "version": 1, "triggers": [] }).to_string(),
        )
        .unwrap();
        assert_eq!(
            remove(&lease, "t-1").unwrap().0,
            StatusCode::NOT_IMPLEMENTED
        );
    }

    #[test]
    fn a_change_takes_only_the_fields_node_reads() {
        let mut fields = trigger("t-1", "b1").as_object().unwrap().clone();
        let body = json!({ "name": "  New name ", "enabled": false, "botId": "b2", "accountId": "a9", "remote": {}, "received": 9 });
        assert!(change(&mut fields, &body, 5, |_| false).unwrap());
        assert_eq!(fields["name"], "New name");
        assert_eq!(fields["enabled"], false);
        assert_eq!(
            (&fields["botId"], &fields["accountId"]),
            (&json!("b1"), &json!("a1"))
        );
        assert_eq!(fields["received"], 1);
        assert!(change(&mut fields, &json!({ "name": " " }), 5, |_| true).is_err());
        assert!(
            change(
                &mut fields,
                &json!({ "preferredThreadId": "other" }),
                5,
                |_| false
            )
            .is_err()
        );
        assert!(
            !change(
                &mut fields,
                &json!({ "preferredThreadId": "mine" }),
                5,
                |_| true
            )
            .unwrap()
        );
        assert!(reconfigures(&json!({ "filter": null })) && !reconfigures(&json!({ "name": "x" })));
    }

    #[test]
    fn a_bot_watches_only_the_apps_its_access_settings_allow() {
        assert!(may_watch(&json!({}), "gmail"));
        assert!(!may_watch(&json!({ "composio": false }), "gmail"));
        assert!(!may_watch(&json!({ "connectorTools": {} }), "gmail"));
        assert!(!may_watch(
            &json!({ "connectorScopes": { "apps": { "slack": "read" } } }),
            "gmail"
        ));
        assert_eq!(app_label("google_drive"), "Google Drive");
    }
}
