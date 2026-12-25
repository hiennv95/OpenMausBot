use super::read_grant::{ReadGrant, Visibility, caller};
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::routines::input::Platform;
use omb_backend::routines::object::JsObject;
use omb_backend::routines::schedule::Refused;
use omb_backend::routines::store::{
    EVENTS_FILE, LEDGER_FILE, LEDGER_MARK, OWNERS_FILE, Owners, ROUTINES_FILE, Routines,
    ledger_write,
};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{Mode, OFlags, openat};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_BODY: usize = 1_000_000;
const MAX_FILE: usize = 64 * 1024 * 1024;
const MAX_OWNERS: usize = 1_000_000;

#[derive(Clone)]
struct RoutineRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    held: Arc<Mutex<Option<Result<Routines, Refused>>>>,
    automation: Arc<super::automation::Automation>,
}

pub(super) fn router(
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    automation: &Arc<super::automation::Automation>,
) -> Router {
    Router::new()
        .route("/api/routines", any(serve))
        .route("/api/routines/{*rest}", any(serve))
        .route("/api/routine-runs/{*rest}", any(serve))
        .with_state(RoutineRoutes {
            desktop,
            lease,
            held: automation.routines.clone(),
            automation: automation.clone(),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn no_route(method: &Method, path: &str) -> Response {
    answer(
        StatusCode::NOT_FOUND,
        json!({ "error": format!("no route: {method} {path}") }),
    )
}

fn refused(refusal: Refused) -> Response {
    match refusal {
        Refused::Status(status, error) => answer(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            json!({ "error": error }),
        ),
        Refused::Unsupported(what) => answer(
            StatusCode::NOT_IMPLEMENTED,
            json!({ "error": format!("This backend does not keep routines with {what} yet") }),
        ),
    }
}

fn unavailable() -> Response {
    answer(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "error": "Routines could not be read or saved" }),
    )
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

pub(super) fn read_text(root: &File, name: &str, limit: usize) -> io::Result<Option<String>> {
    match folder::read(root, name, limit) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| io::ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `appendFileSync(…, { mode: 0o600, flush: true })`.
fn append(root: &File, name: &str, text: &str) -> io::Result<()> {
    let mut file = File::from(openat(
        root,
        name,
        OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Node reads routines.json once, at start; so is it read here, on the first ask.
fn load(
    lease: &WorkspaceLease,
    now: f64,
    other_people: bool,
) -> io::Result<Result<Routines, Refused>> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    if read_text(&root, EVENTS_FILE, MAX_FILE)?.is_some() {
        return Ok(Err(Refused::Unsupported("event automations")));
    }
    if read_text(&root, "moved.json", MAX_FILE)?.is_some() {
        return Ok(Err(Refused::Unsupported("a frozen move")));
    }
    let text = match read_text(&root, ROUTINES_FILE, MAX_FILE) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            return Ok(Err(Refused::Unsupported("a routines.json this large")));
        }
        Err(error) => return Err(error),
    };
    let ledger = read_text(&root, LEDGER_FILE, MAX_FILE)?;
    let mark = read_text(&root, LEDGER_MARK, MAX_FILE)?;
    if let Err(refusal) = ledger_write(ledger.as_deref(), mark.as_deref(), now) {
        return Ok(Err(refusal));
    }
    let loaded = omb_backend::routines::store::load(text.as_deref(), now);
    if let Ok(routines) = &loaded {
        adopt_existing(&root, lease, routines, other_people)?;
    }
    Ok(loaded)
}

/// The routines, read on the first ask.
pub(super) fn ensure<'a>(
    held: &'a mut Option<Result<Routines, Refused>>,
    lease: &WorkspaceLease,
    automation: &super::automation::Automation,
    now: f64,
) -> io::Result<Result<&'a mut Routines, Refused>> {
    super::automation::drop_stale(&automation.routines_seen, held);
    if held.is_none() {
        let other_people = automation
            .desktop
            .session_authority()
            .is_some_and(|sessions| sessions.has_session_without_admin());
        *held = Some(load(lease, now, other_people)?);
    }
    Ok(match held.as_mut().expect("loaded") {
        Ok(routines) => Ok(routines),
        Err(Refused::Unsupported(what)) => Err(Refused::Unsupported(what)),
        Err(Refused::Status(status, error)) => Err(Refused::Status(*status, error.clone())),
    })
}

/// `adoptExistingRoutines`: on a desktop that has kept no records yet, every routine is its owner's, and the file that
/// says records are kept is written. Node does this at start; here it is done when routines are first read.
fn adopt_existing(
    root: &File,
    lease: &WorkspaceLease,
    routines: &Routines,
    other_people: bool,
) -> io::Result<()> {
    let existed = !matches!(folder::read(root, OWNERS_FILE, 0), Err(error) if error.kind() == io::ErrorKind::NotFound);
    if existed || other_people || std::env::var_os("OMB_ADMIN_MEMBERSHIP").is_some() {
        return Ok(());
    }
    let mut records = Owners::read(None);
    for routine in &routines.routines {
        if let Some(id) = routine.get("id").and_then(Value::as_str) {
            records.record(id, routine);
        }
    }
    save_owners(lease, &records)
}

pub(super) fn bot_present(lease: &WorkspaceLease) -> io::Result<impl Fn(&str) -> bool> {
    let bots = read_leased_part(lease, Part::Bots).map_err(|_| io::Error::other("roster"))?;
    let present: Vec<String> = bots
        .as_array()
        .into_iter()
        .flatten()
        .filter(|bot| !omb_backend::routines::object::truthy(bot.get("home")))
        .filter_map(|bot| bot.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok(move |id: &str| present.iter().any(|bot| bot == id))
}

/// One save as Node makes it: routines.json whole, then the ledger when the routines' fingerprint moved.
pub(super) fn save(
    lease: &WorkspaceLease,
    routines: &Routines,
    before: &str,
    now: f64,
) -> io::Result<()> {
    let root = lease.open_root()?;
    folder::write_private_atomic(
        &root,
        ROUTINES_FILE,
        ".routines.json.",
        routines.file_text().as_bytes(),
    )?;
    if routines.fingerprint() == before {
        return Ok(());
    }
    let ledger = read_text(&root, LEDGER_FILE, MAX_FILE)?;
    let mark = read_text(&root, LEDGER_MARK, MAX_FILE)?;
    let Ok(write) = ledger_write(ledger.as_deref(), mark.as_deref(), now) else {
        return Err(io::Error::other("ledger"));
    };
    append(&root, LEDGER_FILE, &write.append)?;
    if let Some(whole) = write.rewrite {
        folder::write_private_atomic(&root, LEDGER_FILE, ".routines.ledger.", whole.as_bytes())?;
    }
    folder::write_private_atomic(&root, LEDGER_MARK, ".routines.mark.", write.mark.as_bytes())
}

fn owners(lease: &WorkspaceLease) -> io::Result<Owners> {
    let root = lease.open_root()?;
    let text = match read_text(&root, OWNERS_FILE, MAX_OWNERS) {
        Ok(text) => text,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::FileTooLarge | io::ErrorKind::InvalidData
            ) =>
        {
            None
        }
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => None,
        Err(error) => return Err(error),
    };
    Ok(Owners::read(text.as_deref()))
}

fn save_owners(lease: &WorkspaceLease, owners: &Owners) -> io::Result<()> {
    folder::write_private_atomic(
        &lease.open_root()?,
        OWNERS_FILE,
        ".owner-routines.",
        owners.text().as_bytes(),
    )
}

fn query_value<'a>(query: &'a [(String, String)], name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn run_limit(name: &str, fallback: f64) -> Value {
    let hours = std::env::var(name)
        .ok()
        .map(|raw| omb_backend::js_data::number(omb_backend::js_data::trim(&raw)))
        .filter(|hours| {
            hours.fract() == 0.0
                && *hours >= 1.0
                && *hours <= 24.0
                && hours.abs() <= 9_007_199_254_740_991.0
        })
        .unwrap_or(fallback);
    omb_backend::routines::js_json_number(hours * 60.0)
}

fn listing(routines: &Routines, query: &[(String, String)], visible: &Visibility) -> Value {
    let platform = Platform::here();
    let mut body = serde_json::Map::new();
    body.insert(
        "routines".into(),
        routines
            .routines
            .iter()
            .filter(|routine| shown(routine, visible))
            .map(|routine| Routines::with_health(routine, platform))
            .collect(),
    );
    // A run names conversations and carries the text of what started it; only someone who sees everything is sent it.
    let mut runs = if visible.everything() {
        routines.runs.clone()
    } else {
        Vec::new()
    };
    runs.sort_by(|a, b| {
        b["scheduledFor"]
            .as_f64()
            .partial_cmp(&a["scheduledFor"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    body.insert("runs".into(), Value::Array(runs));
    if query_value(query, "history")
        .and_then(|id| routines.find(id))
        .is_some_and(|routine| shown(routine, visible))
    {
        body.insert("occurrences".into(), json!([]));
    }
    body.insert(
        "runLimits".into(),
        json!({ "runMinutes": run_limit("OMB_ROUTINE_RUN_LIMIT_HOURS", 3.0), "goalMinutes": run_limit("OMB_ROUTINE_GOAL_RUN_LIMIT_HOURS", 12.0) }),
    );
    Value::Object(body)
}

enum Target {
    List,
    Wake,
    One(String),
    Run(String),
    Event(String),
    RunAction,
    Other,
}

fn word_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn target(path: &str) -> Target {
    if path == "/api/routines" {
        return Target::List;
    }
    if let Some(rest) = path.strip_prefix("/api/routine-runs/") {
        return match rest.split_once('/') {
            Some((id, "cancel" | "seen")) if word_id(id) => Target::RunAction,
            _ => Target::Other,
        };
    }
    let Some(rest) = path.strip_prefix("/api/routines/") else {
        return Target::Other;
    };
    if rest == "wake" {
        return Target::Wake;
    }
    match rest.split_once('/') {
        None if word_id(rest) => Target::One(rest.to_owned()),
        Some((id, "run")) if word_id(id) => Target::Run(id.to_owned()),
        Some((id, "events" | "simulate")) if word_id(id) => Target::Event(id.to_owned()),
        _ => Target::Other,
    }
}

async fn body_json(body: Body) -> Result<Value, Box<Response>> {
    let too_large = || {
        Box::new(answer(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({ "error": "body too large" }),
        ))
    };
    let bytes = to_bytes(body, MAX_BODY + 1)
        .await
        .map_err(|_| too_large())?;
    if bytes.len() > MAX_BODY {
        return Err(too_large());
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let text = String::from_utf8_lossy(&bytes);
    omb_backend::json_input::from_str::<Value>(&text).map_err(|_| {
        Box::new(answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalid JSON body" }),
        ))
    })
}

/// Pinned Node's `requiredScope` is `client` for this request.
fn client_route(method: &Method, target: &Target) -> bool {
    matches!(
        (method, target),
        (&Method::GET | &Method::POST, Target::List)
            | (&Method::PATCH | &Method::DELETE, Target::One(_))
            | (&Method::POST, Target::Run(_) | Target::RunAction)
    )
}

/// The routine a request names in its path (pinned Node's `pathSubject`), checked before any route answers.
fn named_routine(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/routines/")?;
    let id = rest.split_once('/').map_or(rest, |(id, _)| id);
    (word_id(id) && id != "wake").then_some(id)
}

fn roster(lease: &WorkspaceLease) -> io::Result<serde_json::Map<String, Value>> {
    let mut roster = serde_json::Map::new();
    for (key, part) in [("bots", Part::Bots), ("groups", Part::Rooms)] {
        let records = match read_leased_part(lease, part) {
            Ok(records) => records,
            Err(omb_backend::registry::ReadError::File(error))
                if error.kind() == io::ErrorKind::NotFound =>
            {
                json!([])
            }
            Err(_) => return Err(io::Error::other("roster")),
        };
        roster.insert(key.into(), records);
    }
    Ok(roster)
}

/// Pinned Node's `hiddenRoutineTarget`, the extra bots first as `routineBodyRefusal` asks: a member may name only a bot
/// or room they see, and one they do not see answers as one that does not exist.
fn hidden_target(
    body: &Value,
    visible: &Visibility,
    roster: &serde_json::Map<String, Value>,
) -> Option<&'static str> {
    if visible.everything() {
        return None;
    }
    let known = |key: &str, id: &str| {
        roster[key]
            .as_array()
            .is_some_and(|records| records.iter().any(|record| record["id"] == id))
    };
    let hidden_bot = |id: &str| known("bots", id) && !visible.bot(id);
    let others = body.get("botIds").and_then(Value::as_array);
    if others
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|id| hidden_bot(omb_backend::js_data::trim(id)))
    {
        return Some("no such bot");
    }
    if body
        .get("botId")
        .and_then(Value::as_str)
        .is_some_and(hidden_bot)
    {
        return Some("no such bot");
    }
    body.get("groupId")
        .and_then(Value::as_str)
        .filter(|id| known("groups", id) && !visible.group(id))
        .map(|_| "no such channel")
}

fn shown(routine: &JsObject, visible: &Visibility) -> bool {
    visible.routine(&json!({ "botId": routine.get("botId"), "groupId": routine.get("groupId") }))
}

async fn serve(
    State(routes): State<RoutineRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRead>>,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let target = match (&method, target(&path)) {
        (&Method::PATCH | &Method::DELETE, Target::Wake) => Target::One("wake".to_owned()),
        (_, target) => target,
    };
    let reading = method == Method::GET && matches!(target, Target::List | Target::Wake);
    let grant = match caller(
        &routes.desktop,
        &headers,
        companion.is_some(),
        client_route(&method, &target),
        !reading,
    ) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    let answer = answer_for(&routes, &grant, method, &path, target, query, body).await;
    grant.response(answer)
}

async fn answer_for(
    routes: &RoutineRoutes,
    grant: &ReadGrant,
    method: Method,
    path: &str,
    target: Target,
    query: Option<String>,
    body: Body,
) -> Response {
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
    let mut held = routes.held.lock().await;
    let lease = routes.lease.lock().await;
    let now = now_ms();
    let routines = match ensure(&mut held, &lease, &routes.automation, now) {
        Ok(Ok(routines)) => routines,
        Ok(Err(refusal)) => return refused(refusal),
        Err(_) => return unavailable(),
    };
    let (visible, members_roster) = if grant.member() {
        match roster(&lease) {
            Ok(roster) => (grant.visibility(&roster), roster),
            Err(_) => return unavailable(),
        }
    } else {
        (
            grant.visibility(&serde_json::Map::new()),
            serde_json::Map::new(),
        )
    };
    if named_routine(path)
        .and_then(|id| routines.find(id))
        .is_some_and(|routine| !shown(routine, &visible))
    {
        return answer(StatusCode::NOT_FOUND, json!({ "error": "no such routine" }));
    }
    let zone = jiff::tz::TimeZone::system();
    match (&method, target) {
        (&Method::GET, Target::List) => answer(StatusCode::OK, listing(routines, &query, &visible)),
        (&Method::POST, Target::List) => {
            let body = match body_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if let Some(error) = hidden_target(&body, &visible, &members_roster) {
                return answer(StatusCode::NOT_FOUND, json!({ "error": error }));
            }
            let present = match bot_present(&lease) {
                Ok(present) => present,
                Err(_) => return unavailable(),
            };
            let before = routines.fingerprint();
            let mut next = routines.clone();
            let id = uuid::Uuid::new_v4().to_string();
            let routine = match next.create(&body, id.clone(), now, &zone, &present) {
                Ok(routine) => routine,
                Err(refusal) => return refused(refusal),
            };
            if save(&lease, &next, &before, now).is_err() {
                return unavailable();
            }
            *routines = next;
            if grant.admin() {
                let recorded = owners(&lease).and_then(|mut owners| {
                    owners.record(&id, &routine);
                    save_owners(&lease, &owners)
                });
                if recorded.is_err() {
                    return unavailable();
                }
            }
            answer(
                StatusCode::CREATED,
                json!({ "routine": Routines::with_health(&routine, Platform::here()) }),
            )
        }
        (&Method::PATCH, Target::One(id)) => {
            let body = match body_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
            if let Some(error) = hidden_target(&body, &visible, &members_roster) {
                return answer(StatusCode::NOT_FOUND, json!({ "error": error }));
            }
            let present = match bot_present(&lease) {
                Ok(present) => present,
                Err(_) => return unavailable(),
            };
            let mut authors = match owners(&lease) {
                Ok(owners) => owners,
                Err(_) => return unavailable(),
            };
            let was_owners = routines
                .find(&id)
                .is_some_and(|before| authors.authored(&id, before));
            let before = routines.fingerprint();
            let mut next = routines.clone();
            let routine = match next.update(&id, &body, now, &zone, &present) {
                Ok(Some(routine)) => routine,
                Ok(None) => {
                    return answer(StatusCode::NOT_FOUND, json!({ "error": "no such routine" }));
                }
                Err(refusal) => return refused(refusal),
            };
            if body.get("enabled") == Some(&Value::Bool(false)) {
                next.cancel_queued(&id, true, now);
            }
            if save(&lease, &next, &before, now).is_err() {
                return unavailable();
            }
            *routines = next;
            let changed = if !grant.admin() {
                authors.forget(&id)
            } else if was_owners || body.get("prompt").is_some() {
                authors.record(&id, &routine);
                true
            } else {
                false
            };
            if changed && save_owners(&lease, &authors).is_err() {
                return unavailable();
            }
            answer(
                StatusCode::OK,
                json!({ "routine": Routines::with_health(&routine, Platform::here()) }),
            )
        }
        (&Method::DELETE, Target::One(id)) => {
            let before = routines.fingerprint();
            let mut next = routines.clone();
            next.cancel_queued(&id, false, now);
            if !next.remove(&id) {
                return answer(StatusCode::NOT_FOUND, json!({ "error": "no such routine" }));
            }
            if save(&lease, &next, &before, now).is_err() {
                return unavailable();
            }
            *routines = next;
            let removed = owners(&lease).and_then(|mut owners| {
                if owners.remove(&id) {
                    save_owners(&lease, &owners)
                } else {
                    Ok(())
                }
            });
            if removed.is_err() {
                return unavailable();
            }
            answer(StatusCode::OK, json!({ "ok": true }))
        }
        (&Method::POST, Target::Run(id) | Target::Event(id)) if routines.find(&id).is_none() => {
            answer(StatusCode::NOT_FOUND, json!({ "error": "no such routine" }))
        }
        (&Method::GET, Target::Wake) => answer(StatusCode::OK, routines.wake_hold(now)),
        (&Method::POST, Target::RunAction) => answer(
            StatusCode::NOT_FOUND,
            json!({ "error": "no such active run" }),
        ),
        (&Method::POST, Target::Run(id)) if visible.everything() && routes.automation.enabled() => {
            match routes.automation.run_now(routines, &lease, &id, now) {
                Ok(run) => {
                    routes.automation.kick();
                    answer(StatusCode::CREATED, json!({ "run": run }))
                }
                Err(refusal) => refused(refusal),
            }
        }
        (&Method::POST, Target::Run(_) | Target::Event(_)) => refused(Refused::Unsupported(
            "a scheduler, which this backend does not run",
        )),
        _ => no_route(&method, path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn request(
        method: &str,
        path: &str,
        credential: Option<&str>,
        body: Option<Value>,
    ) -> Request<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1");
        request = match credential {
            Some(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
            None => request.header("x-openmausbot-desktop-owner", OWNER),
        };
        match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        }
    }

    async fn said(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn routine(bot: &str) -> Value {
        json!({ "name": "a", "prompt": "x", "botId": bot, "schedule": { "type": "daily", "time": "09:00" } })
    }

    fn recorded(dir: &std::path::Path) -> Value {
        std::fs::read_to_string(dir.join(OWNERS_FILE)).map_or(Value::Null, |text| {
            serde_json::from_str::<Value>(&text).unwrap()["routines"].clone()
        })
    }

    #[test]
    fn the_client_scope_reaches_what_pinned_node_lists_for_it() {
        let one = || Target::One("r".into());
        assert!(client_route(&Method::GET, &Target::List));
        assert!(client_route(&Method::POST, &Target::List));
        assert!(client_route(&Method::PATCH, &one()));
        assert!(client_route(&Method::DELETE, &one()));
        assert!(client_route(&Method::POST, &Target::Run("r".into())));
        assert!(client_route(&Method::POST, &Target::RunAction));
        assert!(!client_route(&Method::GET, &Target::Wake));
        assert!(!client_route(&Method::POST, &Target::Event("r".into())));
        assert!(!client_route(&Method::GET, &one()));
        assert!(!client_route(&Method::GET, &Target::RunAction));
        assert!(matches!(
            target("/api/routine-runs/a-1/seen"),
            Target::RunAction
        ));
        assert!(matches!(
            target("/api/routine-runs/a/cancel"),
            Target::RunAction
        ));
        assert!(matches!(
            target("/api/routine-runs/seen-all"),
            Target::Other
        ));
        assert!(matches!(
            target("/api/routine-runs/a.b/seen"),
            Target::Other
        ));
        assert_eq!(named_routine("/api/routines/r-1/run"), Some("r-1"));
        assert_eq!(named_routine("/api/routines/r-1"), Some("r-1"));
        assert_eq!(named_routine("/api/routines/wake"), None);
        assert_eq!(named_routine("/api/routines"), None);
    }

    #[tokio::test]
    async fn phones_and_signed_in_members_reach_routines_as_pinned_node_lets_them() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        std::fs::write(
            dir.join("bots.json"),
            json!([
                { "id": "open", "threadId": "open-chat", "tasks": [] },
                { "id": "secret", "threadId": "secret-chat", "tasks": [], "visibility": "admins" }
            ])
            .to_string(),
        )
        .unwrap();
        let desktop = Arc::new(Desktop::for_fixture_test([b'a'; 43]));
        let (authority, token, _) =
            crate::standalone_sessions::StandaloneAuth::read_test_session(desktop.clone(), dir);
        desktop.bind_sessions(&authority).unwrap();
        let lease = Arc::new(Mutex::new(WorkspaceLease::acquire(dir).unwrap()));
        let automation = super::super::automation::Automation::new(desktop.clone(), lease.clone());
        let state = RoutineRoutes {
            desktop: desktop.clone(),
            lease: lease.clone(),
            held: Arc::new(Mutex::new(None)),
            automation: automation.clone(),
        };
        let app = router(desktop, lease, &automation);
        let send = |request| app.clone().oneshot(request);
        let member = Some(token.as_str());

        let (status, body) = said(
            send(request(
                "POST",
                "/api/routines",
                None,
                Some(routine("secret")),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let secret = body["routine"]["id"].as_str().unwrap().to_owned();
        let (_, body) = said(
            send(request(
                "POST",
                "/api/routines",
                None,
                Some(routine("open")),
            ))
            .await
            .unwrap(),
        )
        .await;
        let open = body["routine"]["id"].as_str().unwrap().to_owned();
        assert!(recorded(dir).get(&secret).is_some() && recorded(dir).get(&open).is_some());

        let (status, body) = said(
            send(request("GET", "/api/routines", member, None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let listed: Vec<_> = body["routines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect();
        assert_eq!(listed, vec![json!(open)]);
        let (_, body) = said(
            send(request(
                "GET",
                &format!("/api/routines?history={secret}"),
                member,
                None,
            ))
            .await
            .unwrap(),
        )
        .await;
        assert!(body.get("occurrences").is_none());

        let before = std::fs::read(dir.join(ROUTINES_FILE)).unwrap();
        let (status, body) = said(
            send(request(
                "POST",
                "/api/routines",
                member,
                Some(routine("secret")),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({ "error": "no such bot" }))
        );
        let mut extra = routine("open");
        extra["botIds"] = json!([" secret "]);
        let (status, body) = said(
            send(request("POST", "/api/routines", member, Some(extra)))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({ "error": "no such bot" }))
        );
        for (method, path) in [
            ("PATCH", format!("/api/routines/{secret}")),
            ("DELETE", format!("/api/routines/{secret}")),
            ("POST", format!("/api/routines/{secret}/run")),
        ] {
            let (status, body) = said(
                send(request(method, &path, member, Some(json!({ "name": "b" }))))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(
                (status, body),
                (StatusCode::NOT_FOUND, json!({ "error": "no such routine" })),
                "{method} {path}"
            );
        }
        assert_eq!(std::fs::read(dir.join(ROUTINES_FILE)).unwrap(), before);

        let (status, body) = said(
            send(request(
                "POST",
                "/api/routines",
                member,
                Some(routine("open")),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let theirs = body["routine"]["id"].as_str().unwrap().to_owned();
        assert!(recorded(dir).get(&theirs).is_none());

        let (status, _) = said(
            send(request(
                "PATCH",
                &format!("/api/routines/{open}"),
                member,
                Some(json!({ "name": "b" })),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(recorded(dir).get(&open).is_none());
        assert!(recorded(dir).get(&secret).is_some());

        let (status, body) = said(
            send(request("POST", "/api/routine-runs/r-1/seen", member, None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            (status, body),
            (
                StatusCode::NOT_FOUND,
                json!({ "error": "no such active run" })
            )
        );
        let (status, body) = said(
            send(request("GET", "/api/routines/wake", member, None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["errorParams"]["scope"], "admin");

        let keyless = Request::builder()
            .method("POST")
            .uri("/api/routines")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .body(Body::from(routine("open").to_string()))
            .unwrap();
        assert_eq!(send(keyless).await.unwrap().status(), StatusCode::FORBIDDEN);

        let phone = |method: &str, path: String, body: Option<Value>| {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            let state = &state;
            async move {
                answer_for(
                    state,
                    &ReadGrant::Companion,
                    method,
                    &path,
                    target(&path),
                    None,
                    body.map_or_else(Body::empty, |body| Body::from(body.to_string())),
                )
                .await
            }
        };
        let (status, body) =
            said(phone("POST", "/api/routines".into(), Some(routine("secret"))).await).await;
        assert_eq!(status, StatusCode::CREATED);
        let phones = body["routine"]["id"].as_str().unwrap().to_owned();
        assert!(recorded(dir).get(&phones).is_some());
        let (status, _) = said(
            phone(
                "PATCH",
                format!("/api/routines/{open}"),
                Some(json!({ "prompt": "y" })),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(recorded(dir).get(&open).is_some());
        let (_, body) = said(phone("GET", "/api/routines".into(), None).await).await;
        assert_eq!(body["routines"].as_array().unwrap().len(), 4);
        let (status, body) =
            said(phone("POST", format!("/api/routines/{open}/run"), None).await).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
        let (status, _) =
            said(phone("DELETE", format!("/api/routines/{phones}"), None).await).await;
        assert_eq!(status, StatusCode::OK);
        assert!(recorded(dir).get(&phones).is_none());
    }
}
