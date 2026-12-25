use super::move_state::{phone_session, require_desktop_main, require_one_owner};
use super::{Reads, error};
use crate::workspace::CompanionRead;
use crate::workspace::projection::same_model;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omb_backend::cloud_send::chats::{self, Person, Roster};
use omb_backend::cloud_send::{arrived, copied, file_writes, files, kinds, moves};
use omb_backend::cloud_send::{bodies, transcript::stored_name};
use omb_backend::cloud_send::{sends, settings};
use omb_backend::js_data;
use omb_backend::registry::{Part, ReadError, read_leased_part};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::io;
use std::path::PathBuf;

mod attachment;
pub(super) mod automations;
mod changes;
pub(in crate::workspace) mod config_save;
mod kind_bot;
mod kind_library;
mod manifest;
mod memory_route;
mod summary;

const PREFIX: &str = "/api/cloud-send";
const ATTACHMENT_MAX_BYTES: u64 = 100 * 1024 * 1024;
const VERIFY_BODY_MAX: usize = 2 * 1024 * 1024;
const NAMES_BODY_MAX: usize = 256 * 1024;
const UNSERVED: &str = "This part of a move to My Cloud is not available on this server yet.";
const SCOPE_GONE: &str = "This move's bots are no longer known here.";

struct Caller {
    phone: bool,
    owner: bool,
    home: bool,
    person: Option<String>,
}

fn no_store(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn answer(status: StatusCode, body: Value) -> Response {
    no_store((status, Json(body)).into_response())
}

fn say(status: StatusCode, message: &str) -> Response {
    answer(status, json!({ "error": message }))
}

fn unserved() -> Response {
    say(StatusCode::NOT_IMPLEMENTED, UNSERVED)
}

fn not_allowed() -> Response {
    say(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

fn no_route(method: &Method, path: &str) -> Response {
    say(StatusCode::NOT_FOUND, &format!("no route: {method} {path}"))
}

fn query(uri: &Uri, key: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

async fn caller(
    reads: &Reads,
    headers: &axum::http::HeaderMap,
    method: &Method,
) -> Result<Caller, Box<Response>> {
    if let Some(session) = phone_session(reads, headers, method, false)? {
        let owner = require_one_owner(reads, session.email().map(str::to_owned))
            .await
            .is_ok();
        return Ok(Caller {
            phone: true,
            owner,
            home: owner,
            person: owner.then(|| session.person_key()),
        });
    }
    let phone = false;
    super::move_state::authorize(reads, headers, method, false)?;
    let owner = require_desktop_main(reads, headers, false).is_ok();
    Ok(Caller {
        phone,
        owner,
        home: false,
        person: None,
    })
}

pub(super) async fn serve(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: axum::http::HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    freeze: Option<Extension<std::sync::Arc<super::Freeze>>>,
    body: Body,
) -> Response {
    let path = uri.path();
    if companion.is_some() {
        return no_route(&method, path);
    }
    let caller = match caller(&reads, &headers, &method).await {
        Ok(caller) => caller,
        Err(refusal) => return no_store(*refusal),
    };
    if path == "/api/move/freeze" {
        return match (caller.phone, &method, freeze) {
            (true, _, _) => say(
                StatusCode::FORBIDDEN,
                "Only OpenMausBot on this computer can do this.",
            ),
            (false, &Method::GET | &Method::POST | &Method::DELETE, Some(Extension(freeze))) => {
                freeze_route(&reads, &freeze, &method, body).await
            }
            (false, &Method::GET | &Method::POST | &Method::DELETE, None) => unserved(),
            (false, ..) => not_allowed(),
        };
    }
    let scope = match query(&uri, "scope") {
        None => None,
        Some(token) => match reads.moves.scope(&token) {
            Some(bots) => Some(bots),
            None => return say(StatusCode::CONFLICT, SCOPE_GONE),
        },
    };
    let Some(sub) = path.strip_prefix(PREFIX) else {
        return no_route(&method, path);
    };
    let get = method == Method::GET;
    let post = method == Method::POST;
    match sub {
        "" if get => summary::summary_get(&reads, &uri, &caller, scope.as_deref()).await,
        "" => not_allowed(),
        "/manifest" if get => manifest::manifest_get(&reads, &uri, &caller, scope.as_deref()).await,
        "/manifest" => not_allowed(),
        "/changes" if caller.home => say(StatusCode::NOT_FOUND, "not found"),
        "/changes" if get => changes::changes_get(&reads, &uri).await,
        "/changes" => not_allowed(),
        "/files" if get => files_route(&reads, &uri, scope.as_deref()).await,
        "/files" if post => files_post(&reads, &uri, &caller, body).await,
        "/scope" if post => scope_route(&reads, body).await,
        "/home" if post => home_route(&reads, body).await,
        "/scope" | "/home" | "/files" => not_allowed(),
        "/automations-off" if caller.home && post => automations_off(&reads, &caller, body).await,
        "/automations-off" if caller.home => not_allowed(),
        "/kind" if get => kind_get(&reads, &uri).await,
        "/kind" if method == Method::DELETE => kind_delete(&reads, &uri).await,
        "/kind" if method == Method::PUT => kind_put(&reads, &caller, body).await,
        "/copied" if get => copied_get(&reads).await,
        "/copied" if post => copied_post(&reads, &caller, body).await,
        "/memory" if get => memory_route::memory_get(&reads, &uri).await,
        "/memory" if post => memory_route::memory_post(&reads, &caller, body).await,
        "/kind" | "/copied" | "/memory" => not_allowed(),
        "/lease" if caller.home && post => lease_route(&reads, &caller, body).await,
        "/arrived" if caller.home && post => arrived_route(&reads, &caller, body).await,
        "/lease" | "/arrived" if caller.home => not_allowed(),
        "/verify-secrets" if !caller.home => say(StatusCode::NOT_FOUND, "not found"),
        "/verify-secrets" if post => verify_route(&reads, body).await,
        "/verify-secrets" => not_allowed(),
        "/chats" | "/chats/ids" | "/chats/rows" | "/chats/verify" | "/chats/attachments"
        | "/chats/settings" | "/chats/owner" => {
            chats_route(&reads, &uri, &method, &caller, sub, scope.as_deref(), body).await
        }
        _ if sub.starts_with("/chats/") => {
            attachment_route(&reads, &method, sub, &headers, body).await
        }
        _ => no_route(&method, path),
    }
}

fn io_failed(what: &str, cause: &io::Error) -> Response {
    eprintln!("cloud send: {cause}");
    say(
        StatusCode::SERVICE_UNAVAILABLE,
        &format!("Could not read this computer's {what}."),
    )
}

fn records(
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    part: Part,
) -> io::Result<Vec<Value>> {
    match read_leased_part(lease, part) {
        Ok(Value::Array(records)) => Ok(records),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "roster is not a list",
        )),
        Err(ReadError::File(error)) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(io::Error::other(format!("{error:?}"))),
    }
}

/// The messages database, or an empty one while this workspace has none yet.
fn with_rows<T>(reads: &Reads, work: impl FnOnce(&Connection) -> io::Result<T>) -> io::Result<T> {
    let mut guard = reads.history.database()?;
    match guard.as_mut() {
        Some(db) => {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(io::Error::other)?;
            work(&tx)
        }
        None => {
            let empty = Connection::open_in_memory().map_err(io::Error::other)?;
            empty
                .execute_batch(
                    "CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER, role TEXT, kind TEXT, text TEXT, json TEXT NOT NULL);
                     CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
                )
                .map_err(io::Error::other)?;
            work(&empty)
        }
    }
}

async fn directory(reads: &Reads) -> io::Result<PathBuf> {
    let lease = reads.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        lease.ensure_current()?;
        Ok(lease.directory().to_owned())
    })
    .await
    .map_err(io::Error::other)?
}

fn roster_in(
    reads: &Reads,
    lease: &omb_backend::workspace_lease::WorkspaceLease,
) -> io::Result<(Vec<Value>, Vec<Value>, PathBuf)> {
    lease.ensure_current()?;
    let mut bots = records(lease, Part::Bots)?;
    if !lease
        .directory()
        .join("thread-model-copies-cleared")
        .try_exists()?
    {
        without_model_copies(&mut bots);
    }
    mark_running(
        &mut bots,
        &reads
            .app
            .workspace
            .state
            .lock()
            .expect("workspace lock")
            .snapshot["bots"],
    );
    Ok((
        bots,
        records(lease, Part::Rooms)?,
        lease.directory().to_owned(),
    ))
}

async fn roster(reads: &Reads) -> io::Result<(Vec<Value>, Vec<Value>, PathBuf)> {
    let lease = reads.lease.clone().lock_owned().await;
    let reads = reads.clone();
    tokio::task::spawn_blocking(move || roster_in(&reads, &lease))
        .await
        .map_err(io::Error::other)?
}

/// A turn that runs now is known to the server, not to its records.
fn mark_running(bots: &mut [Value], shown: &Value) {
    for bot in bots {
        let live = shown
            .as_array()
            .and_then(|shown| shown.iter().find(|live| live["id"] == bot["id"]))
            .unwrap_or(&Value::Null);
        bot["busy"] = json!(live["busy"] == true);
        for task in bot["tasks"].as_array_mut().into_iter().flatten() {
            task["busy"] = json!(live["tasks"].as_array().is_some_and(|tasks| {
                tasks
                    .iter()
                    .any(|one| one["threadId"] == task["threadId"] && one["busy"] == true)
            }));
        }
    }
}

fn without_model_copies(bots: &mut [Value]) {
    for bot in bots {
        let model = bot["modelSelection"].clone();
        let Some(tasks) = bot.get_mut("tasks").and_then(Value::as_array_mut) else {
            continue;
        };
        for task in tasks {
            if task
                .get("modelSelection")
                .is_some_and(|own| own.is_object() && same_model(own, &model))
                && let Some(task) = task.as_object_mut()
            {
                task.remove("modelSelection");
            }
        }
    }
}

enum Outcome {
    Found(Value),
    NoConversation,
    BadBody,
}

fn valid_id(text: &str, limit: usize) -> bool {
    (1..=limit).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

async fn read_body(body: Body, limit: usize) -> Result<Value, Box<Response>> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_slice(&bytes)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body").into())
}

async fn chats_route(
    reads: &Reads,
    uri: &Uri,
    method: &Method,
    caller: &Caller,
    sub: &str,
    scope: Option<&std::collections::HashSet<String>>,
    body: Body,
) -> Response {
    let (post, get) = (method == Method::POST, method == Method::GET);
    match sub {
        "/chats/settings" if post => return chats_settings(reads, caller, body).await,
        "/chats/owner" if post => return chats_owner(reads, caller, body).await,
        "/chats" if post => return chats_post(reads, caller, body).await,
        "/chats" | "/chats/ids" | "/chats/rows" if !get => return not_allowed(),
        "/chats/verify" | "/chats/attachments" if !post => return not_allowed(),
        "/chats/settings" | "/chats/owner" => return not_allowed(),
        _ => {}
    }
    let sent = match sub {
        "/chats/verify" => Some(read_body(body, VERIFY_BODY_MAX).await),
        "/chats/attachments" => Some(read_body(body, NAMES_BODY_MAX).await),
        _ => None,
    };
    let sent = match sent.transpose() {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (bots, rooms, dir) = match roster(reads).await {
        Ok(found) => found,
        Err(cause) => return io_failed("chats", &cause),
    };
    let reads = reads.clone();
    let (route, uri, stamps) = (sub.to_owned(), uri.clone(), caller.phone || !caller.owner);
    let scope = scope.cloned();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let chosen = scope
            .as_ref()
            .filter(|_| {
                query(&uri, "bot")
                    .filter(|bot| valid_id(bot, 128))
                    .is_none()
            })
            .map(|chosen| scoped_roster(&bots, &rooms, chosen));
        let roster = match &chosen {
            Some((bots, rooms)) => Roster { bots, rooms },
            None => Roster {
                bots: &bots,
                rooms: &rooms,
            },
        };
        let shown = dir.to_string_lossy().into_owned();
        let folder = dir.join("attachments");
        let asked = |key: &str| query(&uri, key);
        let thread = asked("thread").unwrap_or_default();
        let found = |value: Option<Value>, missing: Outcome| value.map_or(missing, Outcome::Found);
        match route.as_str() {
            "/chats" => {
                let only = asked("bot").filter(|bot| valid_id(bot, 128));
                with_rows(&reads, |db| {
                    let (mut answer, threads) =
                        chats::conversations(db, &roster, &shown, only.as_deref())?;
                    if asked("attachments").as_deref() == Some("1") {
                        let sizes = chats::attachment_names(db, &threads, &shown)?
                            .into_iter()
                            .filter_map(|name| {
                                attachment::size_of(&folder, &name)
                                    .map(|size| json!({"name": name, "size": size}))
                            })
                            .collect::<Vec<_>>();
                        answer["attachments"] = Value::Array(sizes);
                    }
                    Ok(Outcome::Found(answer))
                })
            }
            "/chats/ids" => {
                let from = js_data::number(&asked("from").unwrap_or_else(|| "0".into()));
                with_rows(&reads, |db| {
                    Ok(found(
                        chats::ids(db, &roster, &thread, from)?,
                        Outcome::NoConversation,
                    ))
                })
            }
            "/chats/rows" => {
                let after = js_data::number(&asked("after").unwrap_or_else(|| "0".into()));
                let id = asked("id");
                with_rows(&reads, |db| {
                    Ok(found(
                        chats::page(db, &roster, &shown, &thread, after, id.as_deref())?,
                        Outcome::NoConversation,
                    ))
                })
            }
            "/chats/verify" => match sent.as_ref().and_then(bodies::verify) {
                Some(asked) => with_rows(&reads, |db| {
                    chats::verify(db, &roster, &asked, stamps).map(Outcome::Found)
                }),
                None => Ok(Outcome::BadBody),
            },
            _ => match sent.as_ref().and_then(bodies::names) {
                Some(names) => {
                    let mut seen = std::collections::HashSet::new();
                    let missing: Vec<String> = names
                        .into_iter()
                        .filter(|name| {
                            seen.insert(name.clone())
                                && stored_name(name)
                                && !attachment::held(&folder, name)
                        })
                        .collect();
                    Ok(Outcome::Found(json!({ "missing": missing })))
                }
                None => Ok(Outcome::BadBody),
            },
        }
    })
    .await;
    match (result, sub) {
        (Ok(Ok(Outcome::Found(value))), _) => answer(StatusCode::OK, value),
        (Ok(Ok(Outcome::NoConversation)), _) => say(StatusCode::NOT_FOUND, "no such conversation"),
        (Ok(Ok(Outcome::BadBody)), "/chats/verify") => say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, conversations: [{ threadId, ids, path }] }, at most 5000 ids of each",
        ),
        (Ok(Ok(Outcome::BadBody)), _) => say(StatusCode::BAD_REQUEST, "send { names }"),
        (Ok(Err(cause)), _) => io_failed("chats", &cause),
        (Err(_), _) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's chats.",
        ),
    }
}

async fn attachment_route(
    reads: &Reads,
    method: &Method,
    sub: &str,
    headers: &axum::http::HeaderMap,
    body: Body,
) -> Response {
    let Some(name) = sub
        .strip_prefix("/chats/attachment/")
        .filter(|name| !name.is_empty() && !name.contains('/'))
    else {
        return not_allowed();
    };
    if !stored_name(name) {
        return say(StatusCode::NOT_FOUND, "no such attachment");
    }
    if method == Method::POST {
        return attachment_post(reads, name, headers, body).await;
    }
    if method != Method::GET {
        return not_allowed();
    }
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let folder = match directory(reads).await {
        Ok(dir) => dir.join("attachments"),
        Err(cause) => return io_failed("chats", &cause),
    };
    let name = name.to_owned();
    let opened = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        attachment::open_contained(&folder, &name).filter(|(_, size)| *size <= ATTACHMENT_MAX_BYTES)
    })
    .await;
    let Ok(Some((file, size))) = opened else {
        return say(StatusCode::NOT_FOUND, "no such attachment");
    };
    let mut response = Response::new(attachment::body(file, size));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

const FILE_PART_BYTES: usize = 8 * 1024 * 1024;

fn part_query(uri: &Uri) -> Option<(String, u64, usize)> {
    let mut last = std::collections::HashMap::new();
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        last.insert(name.into_owned(), value.into_owned());
    }
    let whole = |key: &str, least: f64, most: f64| {
        let number = js_data::number(last.get(key)?);
        (number.fract() == 0.0 && number >= least && number <= most).then_some(number)
    };
    let path = last
        .get("path")
        .filter(|path| path.encode_utf16().count() <= 4096)?;
    let offset = whole("offset", 0.0, 9_007_199_254_740_991.0)?;
    let length = whole("length", 1.0, FILE_PART_BYTES as f64)?;
    Some((path.clone(), offset as u64, length as usize))
}

/// A move of only these bots: their conversations, and the rooms that go with all their bots (a room's other members may
/// be a default bot, which every place has of its own).
fn scoped_roster(
    bots: &[Value],
    rooms: &[Value],
    chosen: &std::collections::HashSet<String>,
) -> (Vec<Value>, Vec<Value>) {
    let kept = |id: &str| chosen.contains(id);
    let default = |id: &str| {
        bots.iter()
            .find(|bot| bot["id"] == id)
            .is_some_and(|bot| js_truthy(&bot["defaultBot"]))
    };
    let goes = |room: &Value| {
        let members: Vec<&str> = room["memberIds"]
            .as_array()
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        members.iter().any(|id| kept(id)) && members.iter().all(|id| kept(id) || default(id))
    };
    (
        bots.iter()
            .filter(|bot| bot["id"].as_str().is_some_and(kept))
            .cloned()
            .collect(),
        rooms.iter().filter(|room| goes(room)).cloned().collect(),
    )
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

async fn files_route(
    reads: &Reads,
    uri: &Uri,
    scope: Option<&std::collections::HashSet<String>>,
) -> Response {
    let part = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .any(|(name, _)| name == "path");
    let bot = query(uri, "bot").filter(|bot| valid_id(bot, 128));
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let found = async {
        let (bots, _, _) = roster(reads).await?;
        let lease = reads.lease.clone().lock_owned().await;
        let root = tokio::task::spawn_blocking(move || lease.open_root())
            .await
            .map_err(io::Error::other)??;
        Ok::<_, io::Error>((bots, root))
    }
    .await;
    let (bots, root) = match found {
        Ok(found) => found,
        Err(cause) => return io_failed("files", &cause),
    };
    let wanted: Vec<String> = bots
        .iter()
        .filter_map(|record| record["id"].as_str())
        .filter(|id| match (&bot, scope) {
            (Some(only), _) => only == id,
            (None, Some(chosen)) => chosen.contains(*id),
            (None, None) => true,
        })
        .map(str::to_owned)
        .collect();
    let part = part.then(|| part_query(uri));
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match part {
            Some(Some((path, offset, length))) => {
                let bytes = if omb_backend::bot_move_files::moved_file_path(&path) {
                    files::read_part(&root, &path, offset, length)?
                } else {
                    None
                };
                Ok(Err(bytes))
            }
            Some(None) => Ok(Err(None)),
            None => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |since| since.as_secs_f64() * 1000.0);
                files::tidy_partials(&root, now);
                let listed = files::list(
                    &root,
                    &wanted.iter().map(String::as_str).collect::<Vec<_>>(),
                )?;
                let files: Vec<Value> = listed
                    .iter()
                    .map(
                        |file| json!({"path": file.path, "size": file.size, "sha256": file.sha256}),
                    )
                    .collect();
                let space = files::space(&root)
                    .map(|(free, volume)| json!({"freeBytes": free, "volumeBytes": volume}));
                Ok::<_, io::Error>(Ok(json!({"v": 1, "files": files, "space": space})))
            }
        }
    })
    .await;
    match result {
        Ok(Ok(Ok(listing))) => answer(StatusCode::OK, listing),
        Ok(Ok(Err(Some(bytes)))) => {
            let length = bytes.len();
            let mut response = Response::new(Body::from(bytes));
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(Ok(Err(None))) => say(StatusCode::NOT_FOUND, "no such bot file"),
        Ok(Err(cause)) => io_failed("files", &cause),
        Err(_) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's files.",
        ),
    }
}

const FREEZE_POST_SHAPE: &str = "send { cloud, place? }: the home's address, and its name when it is a server of the person's own";
const FREEZE_DELETE_SHAPE: &str =
    "send {}, or { automations: \"off\" } to lift it with every automation off";
const AUTOMATIONS_UNSERVED: &str = "An automation here cannot be switched off by this server, so the freeze is not lifted. Nothing was changed.";

fn freeze_input(body: &Value) -> Option<(Option<String>, Option<String>)> {
    let object = body.as_object()?;
    let cloud = match object.get("cloud") {
        None => None,
        Some(Value::String(text)) => {
            let cloud: String = js_data::trim(text)
                .chars()
                .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
                .collect();
            if cloud.chars().count() > 300 || url::Url::parse(js_data::trim(text)).is_err() {
                return None;
            }
            Some(cloud)
        }
        Some(_) => return None,
    };
    let place = match object.get("place") {
        None => None,
        Some(Value::String(text)) => {
            let place = js_data::trim(text);
            if !(1..=120).contains(&place.chars().count()) {
                return None;
            }
            Some(place.to_owned())
        }
        Some(_) => return None,
    };
    Some((cloud, place))
}

async fn freeze_route(
    reads: &Reads,
    freeze: &std::sync::Arc<super::Freeze>,
    method: &Method,
    body: Body,
) -> Response {
    let sent = if *method == Method::GET {
        Value::Null
    } else {
        match read_body(body, 4096).await {
            Ok(sent) => sent,
            Err(refusal) => return *refusal,
        }
    };
    let freeze = freeze.clone();
    let reads = reads.clone();
    let method = method.clone();
    let done = tokio::task::spawn_blocking(move || match method {
        Method::GET => Ok(answer(
            StatusCode::OK,
            freeze.describe(super::move_freeze::busy(&reads)),
        )),
        Method::POST => match freeze_input(&sent) {
            None => Ok(say(StatusCode::BAD_REQUEST, FREEZE_POST_SHAPE)),
            Some((cloud, place)) => {
                let _lease = reads.lease.blocking_lock();
                freeze
                    .freeze(cloud, place, || super::move_freeze::busy(&reads))
                    .map(|froze| match froze {
                        super::move_freeze::Froze::Done => {
                            answer(StatusCode::OK, json!({"frozen": true}))
                        }
                        super::move_freeze::Froze::Busy(who) => super::move_freeze::conflict(&who),
                    })
            }
        },
        _ => match sent.as_object().map(|object| object.get("automations")) {
            Some(None) => freeze
                .thaw()
                .map(|()| answer(StatusCode::OK, json!({"frozen": false}))),
            Some(Some(Value::String(word))) if word == "off" => {
                let lease = match reads.app.workspace.writes.get() {
                    Some(writes) => writes.writable.lease.blocking_lock(),
                    None => reads.lease.blocking_lock(),
                };
                match super::move_off::switch_off(&reads.app.workspace, &lease, None)? {
                    None => Ok(say(StatusCode::NOT_IMPLEMENTED, AUTOMATIONS_UNSERVED)),
                    Some(_) => freeze
                        .thaw()
                        .map(|()| answer(StatusCode::OK, json!({"frozen": false}))),
                }
            }
            _ => Ok(say(StatusCode::BAD_REQUEST, FREEZE_DELETE_SHAPE)),
        },
    })
    .await;
    match done {
        Ok(Ok(response)) => no_store(response),
        Ok(Err(cause)) => {
            eprintln!("move freeze: {cause}");
            super::move_freeze::unavailable()
        }
        Err(_) => super::move_freeze::unavailable(),
    }
}

const FILES_SHAPE: &str = "send ?path, size, sha256, offset and mode";

async fn files_post(reads: &Reads, uri: &Uri, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can move files into it.",
        );
    }
    let last: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
    let Some(put) = bodies::put(&last) else {
        return say(StatusCode::BAD_REQUEST, FILES_SHAPE);
    };
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let found = async {
        let (bots, _, _) = roster(reads).await?;
        let lease = reads.lease.clone().lock_owned().await;
        let root = tokio::task::spawn_blocking(move || lease.open_root())
            .await
            .map_err(io::Error::other)??;
        Ok::<_, io::Error>((bots, root))
    }
    .await;
    let (bots, root) = match found {
        Ok(found) => found,
        Err(cause) => return io_failed("files", &cause),
    };
    let bot = file_writes::bot_of(&put.path)
        .and_then(|id| bots.iter().find(|record| record["id"] == id))
        .cloned();
    let returning = bot
        .as_ref()
        .filter(|record| record["movedTo"]["back"] == true)
        .and_then(|record| record["movedTo"]["at"].as_u64())
        .map(|at| (record_id(bot.as_ref()), at.to_string()));
    let (put, root) = (std::sync::Arc::new(put), std::sync::Arc::new(root));
    let begun = {
        let (put, root, here) = (put.clone(), root.clone(), bot.is_some());
        tokio::task::spawn_blocking(move || file_writes::start(&root, &put, here)).await
    };
    let held = match begun {
        Ok(Ok(file_writes::Start::Take(held))) => held,
        Ok(Ok(file_writes::Start::Answer(done))) => return put_answer(done),
        Ok(Err(cause)) => return io_failed("files", &cause),
        Err(_) => return put_failed(),
    };
    let Some(limit) = file_writes::limit(&put, held) else {
        return put_answer(file_writes::too_long(held));
    };
    let Ok(bytes) = to_bytes(body, limit).await else {
        return put_answer(file_writes::too_long(held));
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let again = returning
            .as_ref()
            .map(|(bot, at)| (bot.as_str(), at.as_str()));
        file_writes::take(&root, &put, &bytes, held, again)
    })
    .await;
    match result {
        Ok(Ok(done)) => put_answer(done),
        Ok(Err(cause)) => io_failed("files", &cause),
        Err(_) => put_failed(),
    }
}

fn record_id(record: Option<&Value>) -> String {
    record
        .and_then(|record| record["id"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn put_answer(done: file_writes::Answer) -> Response {
    answer(
        StatusCode::from_u16(done.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        done.body,
    )
}

fn put_failed() -> Response {
    say(
        StatusCode::SERVICE_UNAVAILABLE,
        "Could not write this computer's files.",
    )
}

const COPIED_SHAPE: &str = "send { v: 1, from: { environmentId, label }, bots }";

async fn data_root(reads: &Reads) -> io::Result<std::fs::File> {
    let lease = reads.lease.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || lease.open_root())
        .await
        .map_err(io::Error::other)?
}

async fn copied_get(reads: &Reads) -> Response {
    let found = async {
        let root = data_root(reads).await?;
        tokio::task::spawn_blocking(move || copied::kept(&root))
            .await
            .map_err(io::Error::other)
    }
    .await;
    match found {
        Ok(bots) => answer(StatusCode::OK, json!({"v": 1, "bots": bots})),
        Err(cause) => io_failed("copied bots", &cause),
    }
}

async fn copied_post(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can copy things into it.",
        );
    }
    let sent = match read_body(body, copied::BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(mut sent) = copied::copy(&sent) else {
        return say(StatusCode::BAD_REQUEST, COPIED_SHAPE);
    };
    let recorded = async {
        let (bots, _, _) = roster(reads).await?;
        let here = |id: &String| bots.iter().any(|record| record["id"] == id.as_str());
        sent.bots.retain(here);
        sent.seen.retain(here);
        let root = data_root(reads).await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        tokio::task::spawn_blocking(move || copied::record(&root, &sent, now))
            .await
            .map_err(io::Error::other)?
    }
    .await;
    match recorded {
        Ok(recorded) => answer(StatusCode::OK, json!({"v": 1, "recorded": recorded})),
        Err(cause) => io_failed("copied bots", &cause),
    }
}

async fn scope_route(reads: &Reads, body: Body) -> Response {
    let sent = match read_body(body, moves::SCOPE_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(bots) = moves::scope_asked(&sent) else {
        return say(StatusCode::BAD_REQUEST, "send { v: 1, bots }");
    };
    answer(
        StatusCode::OK,
        json!({"v": 1, "scope": reads.moves.add_scope(bots)}),
    )
}

fn now_ms() -> io::Result<u64> {
    crate::workspace::now_ms()
}

async fn lease_route(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can move into it.",
        );
    }
    let sent = match read_body(body, moves::LEASE_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(ask) = moves::lease_asked(&sent) else {
        return say(StatusCode::BAD_REQUEST, "send { v: 1, holder, label }");
    };
    match ask {
        moves::Ask::Release { holder } => {
            reads.moves.release(&holder);
            answer(StatusCode::OK, json!({"v": 1, "held": false}))
        }
        moves::Ask::Hold { holder, label } => match now_ms() {
            Err(cause) => io_failed("lease", &cause),
            Ok(now) => match reads.moves.hold(&holder, &label, now) {
                moves::Leased::Busy(held) => answer(
                    StatusCode::CONFLICT,
                    json!({"v": 1, "held": false, "label": held.label, "until": held.until}),
                ),
                moves::Leased::Held { until } => answer(
                    StatusCode::OK,
                    json!({"v": 1, "held": true, "until": until}),
                ),
            },
        },
    }
}

fn told_answer(done: io::Result<Option<usize>>) -> Response {
    match done {
        Ok(Some(told)) => answer(StatusCode::OK, json!({"v": 1, "told": told})),
        Ok(None) => unserved(),
        Err(cause) => io_failed("record of where the bots came from", &cause),
    }
}

/// The webhooks here with their bot's own chat, or None where a line about one cannot be written as Node writes it.
fn told_hooks(
    reads: &Reads,
    lease: &omb_backend::workspace_lease::WorkspaceLease,
) -> io::Result<Option<Vec<arrived::Hook>>> {
    let root = lease.open_root()?;
    let config = crate::workspace::provider_settings::read_config(&root)?;
    let config: Value = omb_backend::json_input::from_slice(&config).unwrap_or(Value::Null);
    let foreign = config["language"].as_str().is_some_and(|tag| {
        !tag.is_empty() && !tag.eq_ignore_ascii_case("en") && !tag.starts_with("en-")
    });
    if foreign || reads.app.workspace.writes.get().is_none() {
        return Ok(None);
    }
    let Some(held) = crate::workspace::history::cloud_send::automations::read(&root)? else {
        return Ok(None);
    };
    let (bots, _, _) = roster_in(reads, lease)?;
    let hooks: Vec<arrived::Hook> = held
        .webhooks
        .list()
        .iter()
        .filter_map(|hook| {
            let bot = bots.iter().find(|bot| bot["id"] == hook["botId"])?;
            Some(arrived::Hook {
                id: hook["id"].as_str()?.to_owned(),
                name: hook["name"].as_str()?.to_owned(),
                thread: bot["threadId"].as_str()?.to_owned(),
            })
        })
        .collect();
    let secret = hooks.iter().any(|hook| {
        omb_backend::template_privacy::redact_credentials(&hook.name, &[]) != hook.name
    });
    Ok((!secret).then_some(hooks))
}

/// Whether the person would also be told what stayed on the computer, which this server does not write.
fn something_stayed(lease: &omb_backend::workspace_lease::WorkspaceLease) -> io::Result<bool> {
    let config = crate::workspace::provider_settings::read_config(&lease.open_root()?)?;
    let config: Value = omb_backend::json_input::from_slice(&config).unwrap_or(Value::Null);
    Ok(config["mcpServers"]
        .as_object()
        .is_some_and(|servers| servers.values().any(|server| !server["runsOn"].is_null())))
}

/// One line of the server's own in a bot's chat.
fn say_in_chat(
    reads: &Reads,
    lease: &omb_backend::workspace_lease::WorkspaceLease,
    thread: &str,
    body: Value,
) -> io::Result<()> {
    let Some(writes) = reads.app.workspace.writes.get() else {
        return Ok(());
    };
    let row = writes
        .writable
        .messages
        .append_activity(lease, thread, body)?;
    let mut state = reads.app.workspace.state.lock().expect("workspace lock");
    if let Some(bot) = state.snapshot["bots"]
        .as_array_mut()
        .expect("projected bots")
        .iter_mut()
        .find(|bot| bot["threadId"] == thread)
    {
        crate::workspace::projection::append_snapshot(bot, &row);
    }
    reads.app.workspace.publish_frame(
        &mut state,
        "message",
        json!({"threadId": thread, "message": row}),
    );
    Ok(())
}

async fn told_lease(
    reads: &Reads,
) -> tokio::sync::OwnedMutexGuard<omb_backend::workspace_lease::WorkspaceLease> {
    match reads.app.workspace.writes.get() {
        Some(writes) => writes.writable.lease.clone().lock_owned().await,
        None => reads.lease.clone().lock_owned().await,
    }
}

async fn arrived_route(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can finish a move into it.",
        );
    }
    let sent = match read_body(body, arrived::BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(asked) = arrived::arrived_asked(&sent) else {
        return say(StatusCode::BAD_REQUEST, "send { v: 1, computer, webhooks }");
    };
    let lease = told_lease(reads).await;
    let reads = reads.clone();
    let done = tokio::task::spawn_blocking(move || -> io::Result<Option<usize>> {
        lease.ensure_current()?;
        if something_stayed(&lease)? {
            return Ok(None);
        }
        let hooks = told_hooks(&reads, &lease)?;
        let root = lease.open_root()?;
        let Some(telling) = arrived::arrive(&root, &asked, now_ms()?, hooks.as_deref())? else {
            return Ok(None);
        };
        let place = asked.place.as_deref().unwrap_or("My Cloud");
        for hook in &telling {
            let name = &hook.name;
            let text = format!(
                "Now that I live on {place}, my webhook \"{name}\" has a new address. Open Automations, choose Copy address on \"{name}\", and paste it into the app that sends to it."
            );
            say_in_chat(&reads, &lease, &hook.thread, json!({"kind": "text", "text": text}))?;
        }
        Ok(Some(telling.len()))
    })
    .await
    .map_err(io::Error::other)
    .and_then(|done| done);
    told_answer(done)
}

/// `POST /api/cloud-send/automations-off`: what a computer brought stops here as its bots go home to it.
async fn automations_off(reads: &Reads, caller: &Caller, body: Body) -> Response {
    const MAX_BODY: usize = 256 * 1024;
    const MAX_KEYS: usize = 2_000;
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can stop its automations.",
        );
    }
    let sent = match read_body(body, MAX_BODY).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let key = |value: &Value| {
        let text = value.as_str()?;
        let (kind, id) = text.split_once(':')?;
        (matches!(kind, "routine" | "call" | "webhook" | "app-event")
            && (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
        .then(|| text.to_owned())
    };
    let keys = sent["keys"]
        .as_array()
        .filter(|keys| keys.len() <= MAX_KEYS && sent["v"].as_f64() == Some(1.0))
        .and_then(|keys| {
            keys.iter()
                .map(key)
                .collect::<Option<std::collections::HashSet<_>>>()
        });
    let Some(keys) = keys else {
        return say(StatusCode::BAD_REQUEST, "send { v: 1, keys }");
    };
    let lease = told_lease(reads).await;
    let workspace = reads.app.workspace.clone();
    let done = tokio::task::spawn_blocking(move || {
        super::move_off::switch_off(&workspace, &lease, Some(&keys))
    })
    .await
    .map_err(io::Error::other)
    .and_then(|done| done);
    match done {
        Ok(Some(off)) => answer(StatusCode::OK, json!({"v": 1, "off": off})),
        Ok(None) => unserved(),
        Err(cause) => io_failed("automations", &cause),
    }
}

async fn home_route(reads: &Reads, body: Body) -> Response {
    let sent = match read_body(body, arrived::BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(only) = arrived::home_asked(&sent) else {
        return say(StatusCode::BAD_REQUEST, "send { v: 1 }");
    };
    let lease = told_lease(reads).await;
    let reads = reads.clone();
    let done = tokio::task::spawn_blocking(move || -> io::Result<Option<usize>> {
        lease.ensure_current()?;
        let hooks = told_hooks(&reads, &lease)?;
        let root = lease.open_root()?;
        let Some(telling) = arrived::home(&root, only.as_ref(), hooks.as_deref())? else {
            return Ok(None);
        };
        for hook in &telling {
            let name = &hook.name;
            let text = format!(
                "I'm back on this computer, so my webhook \"{name}\" has an address here again. Open Automations, choose Copy address on \"{name}\", and paste it into the app that sends to it."
            );
            let body = json!({"kind": "text", "text": text, "textCode": "chat.notice.webhookHome", "textParams": {"name": name}});
            say_in_chat(&reads, &lease, &hook.thread, body)?;
        }
        Ok(Some(telling.len()))
    })
    .await
    .map_err(io::Error::other)
    .and_then(|done| done);
    told_answer(done)
}

const NOT_HERE: &str = "not here";

fn kind_not_here() -> Response {
    say(StatusCode::NOT_FOUND, NOT_HERE)
}

async fn kind_get(reads: &Reads, uri: &Uri) -> Response {
    let Some(key) = kinds::parse_key(query(uri, "key").as_deref()) else {
        return kind_not_here();
    };
    match key.kind {
        kinds::Kind::Bot => match roster(reads).await {
            Err(cause) => io_failed("bots", &cause),
            Ok((bots, _, dir)) => {
                let Some(bot) = bots.iter().find(|bot| bot["id"] == key.id.as_str()) else {
                    return kind_not_here();
                };
                answer(
                    StatusCode::OK,
                    json!({"v": 1, "dataDir": dir.to_string_lossy(), "computer": kinds::computer_name(), "record": kinds::bot_record(bot)}),
                )
            }
        },
        kinds::Kind::LibrarySkill => match directory(reads).await {
            Err(cause) => io_failed("skills", &cause),
            Ok(dir) => {
                let library = omb_backend::skills::library::Library::new(dir.clone());
                let held = library.index().get(&key.id).cloned();
                match held.zip(library.read_file(&key.id)) {
                    None => kind_not_here(),
                    Some((entry, text)) => answer(
                        StatusCode::OK,
                        json!({"v": 1, "dataDir": dir.to_string_lossy(), "record": {"entry": entry, "text": text}}),
                    ),
                }
            }
        },
        kinds::Kind::ImportedSkill => imported_get(reads, key.id).await,
        kinds::Kind::Routine | kinds::Kind::Webhook => {
            let webhook = key.kind == kinds::Kind::Webhook;
            match automations::get(reads, webhook, &key.id).await {
                Some(response) => response,
                None => refused_if_named(reads, key.kind, &key.id).await,
            }
        }
        kind => refused_if_named(reads, kind, &key.id).await,
    }
}

async fn imported_get(reads: &Reads, name: String) -> Response {
    let lease = reads.lease.clone().lock_owned().await;
    let found = tokio::task::spawn_blocking(move || -> io::Result<Response> {
        lease.ensure_current()?;
        let dir = lease.directory();
        let Ok(records) = omb_backend::cloud_send::imported::records(dir) else {
            return Ok(unserved());
        };
        if let Some(record) = records
            .into_iter()
            .find(|record| record["name"] == name.as_str())
        {
            return Ok(answer(
                StatusCode::OK,
                json!({"v": 1, "dataDir": dir.to_string_lossy(), "record": record}),
            ));
        }
        // With the person's own Claude Code skills on, Node also sends those, which this server does not read.
        Ok(match manifest::claude_user_skills(&lease.open_root()?)? {
            Some(false) => kind_not_here(),
            _ => unserved(),
        })
    })
    .await;
    match found {
        Ok(Ok(response)) => response,
        Ok(Err(cause)) => io_failed("skills", &cause),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn refused_if_named(reads: &Reads, kind: kinds::Kind, id: &str) -> Response {
    match names_in_stores(reads, kind, id).await {
        Ok(true) => unserved(),
        Ok(false) => kind_not_here(),
        Err(cause) => io_failed("automations", &cause),
    }
}

/// Whether a file of this kind's store has anything to do with the id, which only a store that runs could answer for.
async fn names_in_stores(reads: &Reads, kind: kinds::Kind, id: &str) -> io::Result<bool> {
    let root = data_root(reads).await?;
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let wanted = std::collections::HashSet::from([id.as_str()]);
        moves::files_name(&root, kinds::store_files(kind), &wanted)
    })
    .await
    .map_err(io::Error::other)?
}

async fn kind_delete(reads: &Reads, uri: &Uri) -> Response {
    let key = kinds::parse_key(query(uri, "key").as_deref());
    let Some(key) = key.filter(|key| key.kind == kinds::Kind::AppEvent) else {
        return say(
            StatusCode::BAD_REQUEST,
            "only an app event My Cloud now collects is let go of here",
        );
    };
    match names_in_stores(reads, key.kind, &key.id).await {
        Ok(true) => unserved(),
        Ok(false) => answer(StatusCode::OK, json!({"v": 1, "removed": false})),
        Err(cause) => io_failed("automations", &cause),
    }
}

async fn kind_put(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can move things into it.",
        );
    }
    let sent = match read_body(body, kinds::KIND_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    match kinds::put_asked(&sent) {
        None => say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, key, dataDir, record }",
        ),
        Some(key) if key.kind == kinds::Kind::Bot => kind_bot::put(reads, key.id, &sent).await,
        Some(key) if key.kind == kinds::Kind::LibrarySkill => {
            kind_library::put(reads, key.id, &sent).await
        }
        Some(key) if key.kind == kinds::Kind::ImportedSkill => {
            kind_library::put_imported(reads, key.id, &sent).await
        }
        Some(key) if key.kind == kinds::Kind::Routine => {
            automations::put(reads, false, key.id, &sent).await
        }
        Some(key) if key.kind == kinds::Kind::Webhook => {
            automations::put(reads, true, key.id, &sent).await
        }
        Some(_) => unserved(),
    }
}

async fn verify_route(reads: &Reads, body: Body) -> Response {
    let sent = match read_body(body, kinds::VERIFY_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    if !kinds::verify_asked(&sent) {
        return say(
            StatusCode::BAD_REQUEST,
            "send { nonce }: at least 32 random bytes, base64url",
        );
    }
    let nonce = sent["nonce"].as_str().unwrap_or_default().to_owned();
    let held = async {
        let root = data_root(reads).await?;
        tokio::task::spawn_blocking(move || {
            kinds::credential_fingerprints(&root, &nonce, super::move_mcp::secrets)
        })
        .await
        .map_err(io::Error::other)?
    }
    .await;
    match held {
        Ok(Some(secrets)) => answer(
            StatusCode::OK,
            json!({"v": 1, "vault": 1, "secrets": secrets}),
        ),
        Ok(None) => unserved(),
        Err(cause) => io_failed("credentials", &cause),
    }
}

const NOT_WRITABLE: &str = "This server cannot add rows to a conversation from a send while it cannot write its own conversations.";

enum Sent {
    Answer(Value),
    Unserved(&'static str),
}

async fn chats_post(reads: &Reads, caller: &Caller, body: Body) -> Response {
    let sent = match read_body(body, sends::BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(sent) = sends::sent(&sent) else {
        return say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, dataDir, conversations }",
        );
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let writes = reads.app.workspace.writes.get().cloned();
    let slot = match &writes {
        Some(writes) => match writes.slot() {
            Some(slot) => Some(slot),
            None => {
                return say(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "workspace write in progress",
                );
            }
        },
        None => None,
    };
    let mut lease = match &writes {
        Some(writes) => writes.writable.lease.clone(),
        None => reads.lease.clone(),
    }
    .lock_owned()
    .await;
    let owner = match owner_of(reads, caller) {
        Ok(owner) => owner,
        Err(cause) => return io_failed("chats", &cause),
    };
    let reads = reads.clone();
    let decided = tokio::task::spawn_blocking(move || {
        let _held = (permit, slot);
        let (bots, rooms, dir) = roster_in(&reads, &lease)?;
        let roster = Roster {
            bots: &bots,
            rooms: &rooms,
        };
        let destination = dir.to_string_lossy().into_owned();
        let sections = omb_backend::registry::department_names(&lease).ok();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        let context = sends::Context {
            owner: owner.as_ref(),
            destination: &destination,
            sections: sections.as_deref(),
            now,
        };
        Ok(
            match with_rows(&reads, |db| sends::decide(db, &roster, &sent, &context))? {
                sends::Verdict::Nothing(result) => Sent::Answer(result),
                sends::Verdict::Unserved(why) => Sent::Unserved(why),
                sends::Verdict::Writes(merges, result) => match &writes {
                    Some(writes) => {
                        crate::workspace::writable::cloud_merge::apply(
                            &reads.app.workspace,
                            writes,
                            &mut lease,
                            &merges,
                        )?;
                        Sent::Answer(result)
                    }
                    None => Sent::Unserved(NOT_WRITABLE),
                },
            },
        )
    })
    .await;
    match decided {
        Ok(Ok(Sent::Answer(result))) => answer(StatusCode::OK, result),
        Ok(Ok(Sent::Unserved(why))) => say(
            StatusCode::NOT_IMPLEMENTED,
            &format!("{why} Nothing was changed."),
        ),
        Ok(Err(cause)) => io_failed("chats", &cause),
        Err(_) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's chats.",
        ),
    }
}

async fn attachment_post(
    reads: &Reads,
    name: &str,
    headers: &axum::http::HeaderMap,
    body: Body,
) -> Response {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .map(js_data::number)
        .filter(|length| length.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(length))
        .map(|length| length as u64);
    let Some(permit) = reads.asset_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let folder = async {
        let root = data_root(reads).await?;
        tokio::task::spawn_blocking(move || {
            crate::workspace::folder::ensure_private_dir(&root, "attachments")
        })
        .await
        .map_err(io::Error::other)?
    }
    .await;
    let folder = match folder {
        Ok(folder) => folder,
        Err(cause) => return io_failed("attachments", &cause),
    };
    let saved =
        crate::workspace::attachments::save_named(&folder, name, declared, body.into_data_stream())
            .await;
    drop(permit);
    match saved {
        Ok(stored) => answer(
            if stored {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            json!({"stored": stored}),
        ),
        Err(refusal) => answer(
            refusal.status,
            if refusal.full {
                json!({"error": refusal.message, "full": true})
            } else {
                json!({"error": refusal.message})
            },
        ),
    }
}

fn owner_of(reads: &Reads, caller: &Caller) -> io::Result<Option<Person>> {
    caller
        .person
        .iter()
        .map(|person| {
            Ok(Person {
                person: person.clone(),
                name: reads.history.person()?,
            })
        })
        .next()
        .transpose()
}

const NOT_WRITABLE_SETTINGS: &str =
    "This server cannot set a conversation's settings while it cannot write its own conversations.";
const NOT_WRITABLE_OWNER: &str = "This server cannot mark the owner's lines while it cannot write its own conversations. Nothing was changed.";

async fn chats_settings(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can set its conversations as they were.",
        );
    }
    let sent = match read_body(body, settings::SETTINGS_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(asked) = settings::settings(&sent) else {
        return say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, conversations: [{ threadId, settings }] }",
        );
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let writes = reads.app.workspace.writes.get().cloned();
    let slot = match &writes {
        Some(writes) => match writes.slot() {
            Some(slot) => Some(slot),
            None => {
                return say(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "workspace write in progress",
                );
            }
        },
        None => None,
    };
    let lease = match &writes {
        Some(writes) => writes.writable.lease.clone(),
        None => reads.lease.clone(),
    }
    .lock_owned()
    .await;
    let reads = reads.clone();
    let set = tokio::task::spawn_blocking(move || {
        let _held = (permit, slot);
        let (bots, rooms, _) = roster_in(&reads, &lease)?;
        let roster = Roster {
            bots: &bots,
            rooms: &rooms,
        };
        let config = crate::workspace::provider_settings::read_config(&lease.open_root()?).ok();
        let fleet = config
            .as_deref()
            .and_then(|config| omb_backend::engine::provider_fleet::provider_fleet(config).ok());
        let config: Value = config
            .and_then(|config| omb_backend::json_input::from_slice(&config).ok())
            .unwrap_or_default();
        let adoptions = match settings::adoptions(&roster, &asked, fleet.as_ref(), &config) {
            Ok(adoptions) => adoptions,
            Err(why) => return Ok(Err(why)),
        };
        if adoptions.is_empty() {
            return Ok(Ok(0));
        }
        let Some(writes) = &writes else {
            return Ok(Err(NOT_WRITABLE_SETTINGS));
        };
        crate::workspace::writable::cloud_merge::adopt(
            &reads.app.workspace,
            writes,
            &lease,
            &adoptions,
        )?;
        Ok(Ok(adoptions.len()))
    })
    .await;
    match set {
        Ok(Ok(Ok(changed))) => answer(StatusCode::OK, json!({"v": 1, "changed": changed})),
        Ok(Ok(Err(why))) => say(
            StatusCode::NOT_IMPLEMENTED,
            &format!("{why} Nothing was changed."),
        ),
        Ok(Err(cause)) => io_failed("chats", &cause),
        Err(_) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's chats.",
        ),
    }
}

async fn chats_owner(reads: &Reads, caller: &Caller, body: Body) -> Response {
    if !caller.owner {
        return say(
            StatusCode::FORBIDDEN,
            "Only My Cloud's owner can say which of its lines are theirs.",
        );
    }
    let sent = match read_body(body, settings::OWNER_BODY_MAX).await {
        Ok(sent) => sent,
        Err(refusal) => return *refusal,
    };
    let Some(asked) = settings::owner_ids(&sent) else {
        return say(
            StatusCode::BAD_REQUEST,
            "send { v: 1, conversations: [{ threadId, ids }] }, at most 5000 ids of each",
        );
    };
    let Some(person) = (match owner_of(reads, caller) {
        Ok(person) => person,
        Err(cause) => return io_failed("chats", &cause),
    }) else {
        return answer(StatusCode::OK, json!({"v": 1, "stamped": 0}));
    };
    let Some(permit) = reads.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let writes = reads.app.workspace.writes.get().cloned();
    let slot = match &writes {
        Some(writes) => match writes.slot() {
            Some(slot) => Some(slot),
            None => {
                return say(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "workspace write in progress",
                );
            }
        },
        None => None,
    };
    let lease = match &writes {
        Some(writes) => writes.writable.lease.clone(),
        None => reads.lease.clone(),
    }
    .lock_owned()
    .await;
    let reads = reads.clone();
    let stamped = tokio::task::spawn_blocking(move || {
        let _held = (permit, slot);
        let (bots, rooms, _) = roster_in(&reads, &lease)?;
        let roster = Roster {
            bots: &bots,
            rooms: &rooms,
        };
        let rows = with_rows(&reads, |db| {
            chats::stamped_held(db, &roster, &asked, &person)
        })?;
        if rows.is_empty() {
            return Ok(Ok(0));
        }
        let Some(writes) = &writes else {
            return Ok(Err(NOT_WRITABLE_OWNER));
        };
        crate::workspace::writable::cloud_merge::stamp(
            &reads.app.workspace,
            writes,
            &lease,
            &rows,
        )?;
        Ok(Ok(rows.len()))
    })
    .await;
    match stamped {
        Ok(Ok(Ok(count))) => answer(StatusCode::OK, json!({"v": 1, "stamped": count})),
        Ok(Ok(Err(why))) => say(StatusCode::NOT_IMPLEMENTED, why),
        Ok(Err(cause)) => io_failed("chats", &cause),
        Err(_) => say(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not read this computer's chats.",
        ),
    }
}
