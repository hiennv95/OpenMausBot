use super::{Map, Response, StatusCode, Value, error};
use crate::workspace::writable::ConversationWrites;
use crate::workspace::{folder, own_home};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use omb_backend::js_data::trim;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::json;
use sha2::{Digest, Sha256};

const ROTATION: [&str; 10] = [
    "green", "blue", "red", "orange", "purple", "cyan", "pink", "yellow", "teal", "coral",
];
const KEYS: [&str; 7] = [
    "id",
    "threadId",
    "name",
    "useDefaults",
    "modelSelection",
    "requireAvailableModel",
    "arriving",
];
const MAX_ROSTER_BYTES: usize = 8 * 1024 * 1024;

pub(super) enum Caller {
    DesktopMain,
    Phone,
}

pub(super) struct Arrival {
    pub id: String,
    pub thread: String,
    pub team: Value,
    pub color: &'static str,
}

fn own_id(text: &str, min: usize) -> bool {
    (min..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn personal_team(id: &str) -> bool {
    id == "my-cloud"
        || id
            .strip_prefix("computer-")
            .is_some_and(|rest| !rest.is_empty())
        || id.strip_prefix("place-s").is_some_and(|hex| {
            hex.len() == 8
                && hex
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn self_team(environment_id: &str) -> String {
    let digest = Sha256::digest(environment_id.as_bytes());
    format!(
        "place-s{}",
        digest[..4]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn refuse(status: StatusCode, message: &str) -> Box<Response> {
    Box::new(error(status, message))
}

/// The request that makes a bot arrive by a move: Node's `movesIn`, then the body's own checks, in Node's order.
pub(super) fn check(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    caller: &Caller,
    body: &Map<String, Value>,
    now: u64,
) -> Result<Arrival, Box<Response>> {
    let Some(asked) = body.get("arriving") else {
        unreachable!("only a body that asks to arrive is checked");
    };
    let root = lease
        .open_root()
        .map_err(|_| Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()))?;
    let moves_in = match caller {
        Caller::DesktopMain => true,
        Caller::Phone => own_home::one_owner(&root)
            .map_err(|_| Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()))?,
    };
    if !moves_in {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "forbidden: only a move makes a bot that arrives",
        ));
    }
    let team = asked
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("team"))
        .and_then(Value::as_object)
        .and_then(|team| {
            let id = team.get("id")?.as_str()?;
            let name = trim(team.get("name")?.as_str()?);
            let long = name.encode_utf16().count() > 80;
            let named = !name.is_empty() && !long;
            let valid = id.len() <= 128
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                && personal_team(id);
            (named && valid).then(|| json!({"id": id, "name": name}))
        });
    let (Some(team), Some(id)) = (team, body.get("id").and_then(Value::as_str)) else {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "send arriving: { team: { id, name } } with the bot's own id",
        ));
    };
    let _ = id;
    if team["id"] == self_team(writes.app.desktop.environment_id()).as_str() {
        return Err(refuse(
            StatusCode::CONFLICT,
            "A bot does not move to the place it is in.",
        ));
    }
    if !own_home::takes_move(&root, now)
        .map_err(|_| Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()))?
    {
        return Err(refuse(StatusCode::CONFLICT, own_home::NOT_ONE_OWNER));
    }
    let (id, thread) = kept_ids(writes, lease, body)?;
    let count = roster(lease)
        .map_err(|_| Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()))?
        .len();
    Ok(Arrival {
        id,
        thread,
        team,
        color: ROTATION[count % ROTATION.len()],
    })
}

fn roster(lease: &WorkspaceLease) -> std::io::Result<Vec<Value>> {
    let root = lease.open_root()?;
    let bytes = match folder::read(&root, "bots.json", MAX_ROSTER_BYTES) {
        Ok(bytes) => bytes,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(cause) => return Err(cause),
    };
    Ok(omb_backend::json_input::from_slice::<Vec<Value>>(&bytes).unwrap_or_default())
}

/// Node's `keptBotIds`: the ids a bot keeps when it moves in.
fn kept_ids(
    writes: &ConversationWrites,
    lease: &WorkspaceLease,
    body: &Map<String, Value>,
) -> Result<(String, String), Box<Response>> {
    let bad = || {
        refuse(
            StatusCode::BAD_REQUEST,
            "id and threadId must be ids of letters, digits, - and _ (8 to 128)",
        )
    };
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| own_id(id, 8))
        .ok_or_else(bad)?;
    let thread = match body.get("threadId") {
        None => None,
        Some(Value::String(thread)) if own_id(thread, 8) => Some(thread.as_str()),
        Some(_) => return Err(bad()),
    };
    if id.to_lowercase().starts_with("link-") {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "id must not begin with \"link-\": that is how a bot in another place is addressed here",
        ));
    }
    let taken = |message: &str| refuse(StatusCode::CONFLICT, message);
    let state = writes.app.workspace.state.lock().expect("workspace lock");
    let bots = state.snapshot["bots"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let groups = state.snapshot["groups"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    drop(state);
    let stored =
        roster(lease).map_err(|_| Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()))?;
    let threads_of = |bot: &Value| -> Vec<String> {
        std::iter::once(&bot["threadId"])
            .chain(
                bot["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|task| &task["threadId"]),
            )
            .filter_map(|thread| thread.as_str().map(str::to_owned))
            .collect()
    };
    let in_group = |thread: &str| {
        groups.iter().any(|group| {
            group["threadId"] == thread
                || group["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|task| task["threadId"] == thread)
        })
    };
    let all: Vec<&Value> = bots.iter().chain(stored.iter()).collect();
    let used = |candidate: &str| {
        all.iter().any(|bot| {
            bot["id"] == candidate || threads_of(bot).iter().any(|thread| thread == candidate)
        }) || in_group(candidate)
    };
    let folded = id.to_lowercase();
    if used(id)
        || all.iter().any(|bot| {
            bot["id"]
                .as_str()
                .is_some_and(|other| other.to_lowercase() == folded)
        })
    {
        return Err(taken("a bot with this id already exists here"));
    }
    if let Some(thread) = thread
        && (thread == id || used(thread))
    {
        return Err(taken("this conversation id is already used here"));
    }
    let thread = thread.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    if uuid::Uuid::parse_str(&thread).is_err() {
        return Err(refuse(
            StatusCode::NOT_IMPLEMENTED,
            "this bot creation setting is not available",
        ));
    }
    Ok((id.to_owned(), thread))
}

/// The keys of a body that asks for an arrival and nothing more than a move sends.
pub(super) fn plain(body: &Map<String, Value>) -> Result<(), Box<Response>> {
    if body.keys().all(|key| KEYS.contains(&key.as_str()))
        && body.get("useDefaults") == Some(&Value::Bool(false))
    {
        Ok(())
    } else {
        Err(refuse(
            StatusCode::NOT_IMPLEMENTED,
            "this bot creation setting is not available",
        ))
    }
}

pub(super) fn is_owner_request(headers: &HeaderMap) -> bool {
    !(headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-dest")
        || headers.contains_key(axum::http::header::UPGRADE)
        || headers.contains_key("x-openmausbot-companion"))
}

const LIMIT: usize = 100;
const CEILING: usize = 10_000;

fn limit() -> usize {
    std::env::var("OMB_MAX_WORKSPACE_BOTS")
        .ok()
        .and_then(|raw| {
            let raw = trim(&raw).to_owned();
            raw.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| raw.parse::<usize>().ok())
                .flatten()
        })
        .filter(|asked| *asked >= LIMIT)
        .map_or(LIMIT, |asked| asked.min(CEILING))
}

pub(super) fn at_limit(lease: &WorkspaceLease) -> bool {
    roster(lease).map_or(true, |bots| bots.len() >= limit())
}

pub(super) fn over_limit() -> Response {
    *refuse(
        StatusCode::CONFLICT,
        &format!(
            "This workspace already has {} bots, the most one workspace holds (bots in the archive count too). To add another, delete a bot you no longer need, or create the new bots in another workspace.",
            limit()
        ),
    )
}

/// The body a move sends, as the settings that make the bot: its name and model.
pub(super) fn asked(body: &Map<String, Value>) -> Result<Map<String, Value>, Box<Response>> {
    let bad = |message: &str| refuse(StatusCode::BAD_REQUEST, message);
    if body
        .get("requireAvailableModel")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(bad("requireAvailableModel must be true or false"));
    }
    if body.get("requireAvailableModel") == Some(&Value::Bool(true))
        && !body.contains_key("modelSelection")
    {
        return Err(bad("requireAvailableModel requires modelSelection"));
    }
    plain(body)?;
    if let Some(named) = body.get("modelSelection") {
        let Some(named) = named.as_object() else {
            return Err(bad("modelSelection is not valid"));
        };
        for key in ["instanceId", "model"] {
            if named
                .get(key)
                .and_then(Value::as_str)
                .is_none_or(|text| trim(text).is_empty())
            {
                return Err(bad(&format!("modelSelection.{key} is not valid")));
            }
        }
    }
    let mut asked = Map::new();
    asked.insert("useDefaults".into(), Value::Bool(false));
    if let Some(name) = body.get("name") {
        asked.insert("name".into(), name.clone());
    }
    Ok(asked)
}

/// Node's `checkedModelSelection` for what a move names: the instance and model, and that the instance offers the model
/// when the move asks for that.
pub(super) fn offered(
    lease: &WorkspaceLease,
    body: &Map<String, Value>,
    configured: Value,
) -> Result<Value, Box<Response>> {
    let Some(named) = body.get("modelSelection") else {
        return Ok(configured);
    };
    let bad = |message: &str| refuse(StatusCode::BAD_REQUEST, message);
    let named = named.as_object().expect("a named model is an object");
    let text = |key: &str| trim(named[key].as_str().expect("a named model is text")).to_owned();
    let (instance, model) = (text("instanceId"), text("model"));
    if named.contains_key("effort") || named.contains_key("variant") {
        return Err(refuse(
            StatusCode::NOT_IMPLEMENTED,
            "this bot creation setting is not available",
        ));
    }
    if body.get("requireAvailableModel") == Some(&Value::Bool(true)) {
        let unavailable = || Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response());
        let root = lease.open_root().map_err(|_| unavailable())?;
        let config =
            crate::workspace::provider_settings::read_config(&root).map_err(|_| unavailable())?;
        let fleet = omb_backend::engine::provider_fleet::provider_fleet(&config)
            .map_err(|_| unavailable())?;
        let official = fleet
            .allows_anonymous_codex_catalog()
            .then(|| crate::workspace::provider_startup::official_catalog(&root, lease.directory()))
            .flatten();
        let rows = omb_backend::engine::provider_view::describe_instances(
            &root,
            &fleet,
            official.as_ref(),
        );
        let Some(row) = rows
            .iter()
            .find(|row| row["instanceId"] == instance.as_str())
        else {
            return Err(bad(&format!(
                "model instance \"{instance}\" is unavailable"
            )));
        };
        let models = &row["models"];
        let offered = models["default"] == model.as_str()
            || models["options"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|option| option["id"] == model.as_str());
        if !offered {
            return Err(bad(&format!(
                "model \"{model}\" is not offered by instance \"{instance}\""
            )));
        }
    }
    Ok(json!({"instanceId": instance, "model": model}))
}
