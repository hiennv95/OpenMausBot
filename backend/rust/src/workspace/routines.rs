use super::folder;
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use omb_backend::registry::{Part, read_leased_part};
use omb_backend::routines::input::Platform;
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

fn read_text(root: &File, name: &str, limit: usize) -> io::Result<Option<String>> {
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
fn load(lease: &WorkspaceLease, now: f64) -> io::Result<Result<Routines, Refused>> {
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
        adopt_existing(&root, lease, routines)?;
    }
    Ok(loaded)
}

/// The routines, read on the first ask.
pub(super) fn ensure<'a>(
    held: &'a mut Option<Result<Routines, Refused>>,
    lease: &WorkspaceLease,
    now: f64,
) -> io::Result<Result<&'a mut Routines, Refused>> {
    if held.is_none() {
        *held = Some(load(lease, now)?);
    }
    Ok(match held.as_mut().expect("loaded") {
        Ok(routines) => Ok(routines),
        Err(Refused::Unsupported(what)) => Err(Refused::Unsupported(what)),
        Err(Refused::Status(status, error)) => Err(Refused::Status(*status, error.clone())),
    })
}

/// `adoptExistingRoutines`: on a desktop that has kept no records yet, every routine is its owner's, and the file that
/// says records are kept is written. Node does this at start; here it is done when routines are first read.
fn adopt_existing(root: &File, lease: &WorkspaceLease, routines: &Routines) -> io::Result<()> {
    let existed = !matches!(folder::read(root, OWNERS_FILE, 0), Err(error) if error.kind() == io::ErrorKind::NotFound);
    if existed || std::env::var_os("OMB_ADMIN_MEMBERSHIP").is_some() {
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

fn bot_present(lease: &WorkspaceLease) -> io::Result<impl Fn(&str) -> bool> {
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

fn listing(routines: &Routines, query: &[(String, String)]) -> Value {
    let platform = Platform::here();
    let mut body = serde_json::Map::new();
    body.insert(
        "routines".into(),
        routines
            .routines
            .iter()
            .map(|routine| Routines::with_health(routine, platform))
            .collect(),
    );
    let mut runs = routines.runs.clone();
    runs.sort_by(|a, b| {
        b["scheduledFor"]
            .as_f64()
            .partial_cmp(&a["scheduledFor"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    body.insert("runs".into(), Value::Array(runs));
    if query_value(query, "history").is_some_and(|id| routines.find(id).is_some()) {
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

async fn serve(
    State(routes): State<RoutineRoutes>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let target = target(&path);
    let reading = method == Method::GET && matches!(target, Target::List | Target::Wake);
    let authorized = if reading {
        routes.desktop.authorize_read(&headers).map(|_| ())
    } else {
        routes.desktop.authorize_write(&headers)
    };
    if let Err(refusal) = authorized {
        return crate::protocol::refusal_response(refusal);
    }
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
    let mut held = routes.held.lock().await;
    let lease = routes.lease.lock().await;
    let now = now_ms();
    if held.is_none() {
        match load(&lease, now) {
            Ok(loaded) => *held = Some(loaded),
            Err(_) => return unavailable(),
        }
    }
    let routines = match held.as_mut().expect("loaded") {
        Ok(routines) => routines,
        Err(Refused::Unsupported(what)) => return refused(Refused::Unsupported(what)),
        Err(Refused::Status(status, error)) => {
            return refused(Refused::Status(*status, error.clone()));
        }
    };
    let zone = jiff::tz::TimeZone::system();
    match (&method, target) {
        (&Method::GET, Target::List) => answer(StatusCode::OK, listing(routines, &query)),
        (&Method::POST, Target::List) => {
            let body = match body_json(body).await {
                Ok(body) => body,
                Err(response) => return *response,
            };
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
            let recorded = owners(&lease).and_then(|mut owners| {
                owners.record(&id, &routine);
                save_owners(&lease, &owners)
            });
            if recorded.is_err() {
                return unavailable();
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
            if was_owners || body.get("prompt").is_some() {
                authors.record(&id, &routine);
                if save_owners(&lease, &authors).is_err() {
                    return unavailable();
                }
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
        (&Method::POST, Target::Run(id)) if routes.automation.enabled() => {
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
        _ => no_route(&method, &path),
    }
}
