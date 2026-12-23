use super::{Reads, error};
use crate::standalone_sessions::StandaloneAuth;
use crate::workspace::{CompanionRead, folder, now_ms, own_home};
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use omb_backend::bot_link::{self, Paired, Read, Switch, Word};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::Arc;

const SWITCH_SHAPE: &str = "send { on: true, origin, token, name, cloud: { id, name } }, { on: true, kind, origin, token, name, peer: { id, name }, environmentId }, { on: false, peer? }, { tunnel: \"up\" | \"down\", peer } or { cloud: \"asleep\" | \"awake\", origin }";
pub(super) const NOT_OWN: &str =
    "This place is no longer one person's own, so its links to that person's other places ended.";
const NOT_SERVED: &str = "This server does not serve that part of the link to the person's other places yet. Nothing was changed.";
pub(super) const TRY_LATER: &str =
    "This server does not take work from the person's other places yet. Try again later.";
pub(super) const LINK_OFF: &str = "This link is off. Turn it on again in the app.";
const LINK_ONLY: &str = "This sign-in is only for the link between a computer and its Cloud.";

/// The sign-in of one computer's bot link, found by `guard` on a request that may carry it.
#[derive(Clone)]
pub(crate) struct LinkSession(String);

/// Security invariant: a bot link's sign-in reaches POST sync and GET or PUT file, and nothing else, whatever scopes it
/// carries. It is checked first on every route of the server (Node's `linkSessionRefusal`), and no other route accepts the
/// record as a sign-in (`StandaloneAuth::link_session_of`).
pub(crate) async fn guard(
    State(sessions): State<Arc<crate::desktop::Desktop>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(session) = sessions
        .session_authority()
        .and_then(|sessions| sessions.link_session_of(request.headers()))
    else {
        return next.run(request).await;
    };
    let allowed = match request.uri().path() {
        "/api/bot-link/sync" => request.method() == Method::POST,
        "/api/bot-link/file" => matches!(*request.method(), Method::GET | Method::PUT),
        _ => false,
    };
    if !allowed {
        return error(StatusCode::FORBIDDEN, LINK_ONLY);
    }
    request.extensions_mut().insert(LinkSession(session));
    next.run(request).await
}

pub(super) struct Facts {
    pub(super) state: Read,
    /// A file is there, whatever it reads as.
    pub(super) present: bool,
    pub(super) ended: Vec<bot_link::Ended>,
    pub(super) one_owner: bool,
    pub(super) single: bool,
    pub(super) live: Arc<super::bot_link_sync::Live>,
}

pub(super) fn facts(reads: &Reads, lease: &WorkspaceLease) -> io::Result<Facts> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    let now = now_ms()?;
    let read = |name: &str, limit: usize| match folder::read(&root, name, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let (state, present) = match read(bot_link::STATE_FILE, bot_link::STATE_MAX_BYTES) {
        Ok(None) => (Read::Off, false),
        Ok(Some(bytes)) => (
            bot_link::read(&bytes, reads.app.desktop.environment_id(), now),
            true,
        ),
        Err(_) => (Read::Unserved, true),
    };
    let ended = read(bot_link::ENDED_FILE, bot_link::ENDED_MAX_BYTES)
        .ok()
        .flatten()
        .map_or_else(Vec::new, |bytes| bot_link::ended(&bytes, now));
    Ok(Facts {
        state,
        present,
        ended,
        one_owner: own_home::one_owner(&root)?,
        single: own_home::takes_move(&root, now)?,
        live: reads.link.clone(),
    })
}

pub(super) fn store(lease: &WorkspaceLease, state: Option<&Map<String, Value>>) -> io::Result<()> {
    lease.ensure_current()?;
    let root = lease.open_root()?;
    match state {
        Some(state) => folder::write_private_atomic(
            &root,
            bot_link::STATE_FILE,
            ".bot-link-",
            &serde_json::to_vec(state)?,
        ),
        None => folder::remove(&root, bot_link::STATE_FILE),
    }
}

/// Node's `link.unpair`: the places that ask this one are unlinked and their sign-ins end.
pub(super) fn unpair(
    lease: &WorkspaceLease,
    live: &super::bot_link_sync::Live,
    sessions: Option<&Arc<StandaloneAuth>>,
    state: &Map<String, Value>,
    peer: Option<&str>,
) -> io::Result<()> {
    let (rest, ended) = bot_link::unpair(state, peer);
    store(lease, rest.as_ref())?;
    match &rest {
        None => super::bot_link_file::remove_spool(lease.directory(), None),
        Some(rest) => {
            for key in state["peers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, _)| key)
            {
                if rest["peers"].get(key).is_none() {
                    super::bot_link_file::remove_spool(lease.directory(), Some(key));
                }
            }
        }
    }
    for key in state["peers"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| key)
    {
        if rest
            .as_ref()
            .is_none_or(|rest| rest["peers"].get(key).is_none())
        {
            live.forget(Some(key));
        }
    }
    for id in ended {
        if let Some(sessions) = sessions {
            sessions.revoke_link(&id)?;
        }
    }
    Ok(())
}

pub(super) fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "The link to the person's other places could not be read or kept.",
    )
}

pub(super) async fn json_body(body: Body, limit: usize) -> Result<Value, Response> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    omb_backend::json_input::from_str(&String::from_utf8_lossy(&bytes))
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON body"))
}

fn status(facts: &Facts) -> Response {
    Json(state_of(facts)).into_response()
}

fn state_of(facts: &Facts) -> Value {
    if let Read::Link(state) = &facts.state {
        return super::bot_link_dial::status(state, &facts.live);
    }
    off_status(&facts.ended)
}

fn off_status(ended: &[bot_link::Ended]) -> Value {
    let mut origins: Vec<&str> = Vec::new();
    for ended in ended {
        if !origins.contains(&ended.origin.as_str()) {
            origins.push(&ended.origin);
        }
    }
    if origins.is_empty() {
        json!({"on": false})
    } else {
        json!({"on": false, "ended": origins})
    }
}

pub(super) fn forbidden(message: &'static str) -> Response {
    error(StatusCode::FORBIDDEN, message)
}

fn has_peer(facts: &Facts, key: &str) -> bool {
    matches!(&facts.state, Read::Link(state) if state["peers"].get(key).is_some())
}

const NO_TLS: &str = "This server connects to other places only over plain http (this computer's own address or your tailnet's); https is not served here. Nothing was changed.";

fn conflict(message: String) -> Response {
    (StatusCode::CONFLICT, Json(json!({"error": message}))).into_response()
}

/// A link that ended without its place being told: written down, so it is told when it can next be reached.
fn remember_ended(lease: &WorkspaceLease, origin: &str, token: &str, now: u64) -> io::Result<()> {
    let root = lease.open_root()?;
    let kept = match folder::read(&root, bot_link::ENDED_FILE, bot_link::ENDED_MAX_BYTES) {
        Ok(bytes) => bot_link::ended_entries(&bytes, now),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let kept = bot_link::remember_ended(kept, origin, token, now);
    folder::write_private_atomic(
        &root,
        bot_link::ENDED_FILE,
        ".bot-link-",
        &serde_json::to_vec(&kept)?,
    )
}

pub(super) fn forget_ended(lease: &WorkspaceLease, told: &[String]) -> io::Result<()> {
    let root = lease.open_root()?;
    let mut kept = match folder::read(&root, bot_link::ENDED_FILE, bot_link::ENDED_MAX_BYTES) {
        Ok(bytes) => bot_link::ended_entries(&bytes, now_ms()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    kept.retain(|entry| !told.iter().any(|token| entry["token"] == token.as_str()));
    folder::write_private_atomic(
        &root,
        bot_link::ENDED_FILE,
        ".bot-link-",
        &serde_json::to_vec(&kept)?,
    )
}

async fn switch(reads: &Reads, body: Body) -> Response {
    let value = match json_body(body, 16 * 1024).await {
        Ok(value) => value,
        Err(refusal) => return refusal,
    };
    let Some(switch) = bot_link::switch(&value) else {
        return error(StatusCode::BAD_REQUEST, SWITCH_SHAPE);
    };
    if let Switch::Word {
        word: Word::Awake,
        heard: true,
        origin,
    } = &switch
        && origin.starts_with("http://")
    {
        super::bot_link_dial::tell_ended(reads, origin).await;
    }
    let from_its_side = "That place is linked to this one already, from its own side.";
    let kept = reads.clone();
    locked(reads, move |lease, facts| {
        let reads = kept;
        Ok(match switch {
            Switch::Tunnel { up, key } => {
                if matches!(&facts.state, Read::Link(state)
                    if bot_link::asks(state, &key) && state["links"][&key].get("via").is_some())
                {
                    super::bot_link_dial::tunnel(&reads, &key, up);
                }
                status(&facts)
            }
            Switch::Off { peer } => {
                let Read::Link(state) = &facts.state else {
                    return Ok(status(&facts));
                };
                let keys: Vec<String> = match peer.as_deref() {
                    None => state
                        .get("links")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flatten()
                        .map(|(key, _)| key.clone())
                        .collect(),
                    Some("cloud") => Vec::new(),
                    Some(peer) => vec![peer.strip_prefix('s').unwrap_or(peer).to_owned()],
                };
                let mut current = Some(state.clone());
                for key in keys {
                    if let Some(now) = &current
                        && bot_link::asks(now, &key)
                    {
                        current = super::bot_link_dial::end(lease, &facts.live, now, &key)?;
                    }
                }
                match (&current, peer) {
                    (Some(state), None) => {
                        Json(bot_link::status(state, &|key| facts.live.online(key)))
                            .into_response()
                    }
                    (Some(state), Some(_)) => {
                        Json(super::bot_link_dial::status(state, &facts.live)).into_response()
                    }
                    (None, _) => Json(off_status(&facts.ended)).into_response(),
                }
            }
            Switch::Word {
                word,
                origin,
                heard,
            } => {
                if word == Word::Awake
                    && heard
                    && !origin.starts_with("http://")
                    && facts.ended.iter().any(|ended| ended.origin == origin)
                {
                    return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED));
                }
                status(&facts)
            }
            Switch::Cloud { origin, key } => {
                if has_peer(&facts, &key) {
                    return Ok(error(StatusCode::CONFLICT, from_its_side));
                }
                if !bot_link::cloud_origin_allowed(&origin) {
                    return Ok(error(
                        StatusCode::BAD_REQUEST,
                        "The Cloud's address must be https.",
                    ));
                }
                error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)
            }
            Switch::Other {
                origin,
                key,
                place_matches,
                via,
                on,
            } => {
                if has_peer(&facts, &key) {
                    return Ok(error(StatusCode::CONFLICT, from_its_side));
                }
                if !place_matches {
                    return Ok(error(
                        StatusCode::BAD_REQUEST,
                        "That place is not the one this link was made for.",
                    ));
                }
                if !bot_link::link_origin_allowed(&origin) {
                    return Ok(error(
                        StatusCode::BAD_REQUEST,
                        "That place's address must be https, this computer's own, or one inside your Tailscale network.",
                    ));
                }
                if via
                    && !(origin.starts_with("http://") && bot_link::cloud_origin_allowed(&origin))
                {
                    return Ok(error(
                        StatusCode::BAD_REQUEST,
                        "An SSH tunnel's address is this computer's own.",
                    ));
                }
                if !origin.starts_with("http://") {
                    return Ok(error(StatusCode::NOT_IMPLEMENTED, NO_TLS));
                }
                let current = match &facts.state {
                    Read::Unserved => return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)),
                    Read::Off if facts.present => {
                        return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED));
                    }
                    Read::Off => None,
                    Read::Link(state) => Some(state),
                };
                let now = now_ms()?;
                let turned = match bot_link::turn_on(
                    current,
                    reads.app.desktop.environment_id(),
                    &origin,
                    &on,
                    via,
                    now,
                ) {
                    Ok(turned) => turned,
                    Err(refused) => return Ok(conflict(refused)),
                };
                if let Some((origin, token)) = &turned.untold {
                    remember_ended(lease, origin, token, now)?;
                }
                store(lease, Some(&turned.state))?;
                if turned.untold.is_some() {
                    facts.live.stop_dial(&key);
                    super::bot_link_file::remove_spool(
                        lease.directory(),
                        (!turned.spool_all).then_some(key.as_str()),
                    );
                }
                super::bot_link_dial::start(&reads, &key, via);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let (told, origin) = (reads.clone(), origin.clone());
                    runtime.spawn(async move {
                        super::bot_link_dial::tell_ended(&told, &origin).await;
                    });
                }
                Json(super::bot_link_dial::status(&turned.state, &facts.live)).into_response()
            }
        })
    })
    .await
}

/// Runs `act` with the workspace held and the link's files read afresh.
pub(super) async fn with_lease<T, F>(reads: &Reads, act: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce(&WorkspaceLease, Facts) -> io::Result<T> + Send + 'static,
{
    let lease = reads.lease.clone().lock_owned().await;
    let asked = reads.clone();
    match tokio::task::spawn_blocking(move || {
        let facts = facts(&asked, &lease)?;
        act(&lease, facts)
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        _ => Err(unavailable()),
    }
}

async fn locked<F>(reads: &Reads, act: F) -> Response
where
    F: FnOnce(&WorkspaceLease, Facts) -> io::Result<Response> + Send + 'static,
{
    with_lease(reads, act)
        .await
        .unwrap_or_else(|refusal| refusal)
}

/// A sign-in that is no longer one person's own ends every link that asks this place (Node's `stillOwn`).
pub(super) fn ends_when_shared(
    reads: &Reads,
    lease: &WorkspaceLease,
    facts: &Facts,
) -> io::Result<Option<Response>> {
    if facts.single {
        return Ok(None);
    }
    if let Read::Link(state) = &facts.state {
        unpair(
            lease,
            &reads.link,
            reads.app.desktop.session_authority().as_ref(),
            state,
            None,
        )?;
    }
    Ok(Some(forbidden(NOT_OWN)))
}

async fn pair(
    reads: &Reads,
    headers: &HeaderMap,
    phone: bool,
    method: &Method,
    uri: &Uri,
    body: Body,
) -> Response {
    let owner = {
        let lease = reads.lease.clone().lock_owned().await;
        let asked = reads.clone();
        tokio::task::spawn_blocking(move || facts(&asked, &lease))
            .await
            .ok()
            .and_then(Result::ok)
    };
    let Some(owner) = owner else {
        return unavailable();
    };
    if !(phone && owner.one_owner) {
        return forbidden("Only this place's owner can link their computer to it.");
    }
    if *method == Method::DELETE {
        let computer = uri.query().and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "computer")
                .map(|(_, value)| value.into_owned())
                .filter(|value| value.encode_utf16().count() <= 200)
        });
        let sessions = reads.app.desktop.session_authority();
        let live = reads.link.clone();
        return locked(reads, move |lease, facts| match &facts.state {
            Read::Unserved => Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)),
            Read::Off => Ok(Json(json!({"ok": true})).into_response()),
            Read::Link(state) => {
                unpair(
                    lease,
                    &live,
                    sessions.as_ref(),
                    state,
                    computer.as_deref().map(bot_link::peer_key).as_deref(),
                )?;
                Ok(Json(json!({"ok": true})).into_response())
            }
        })
        .await;
    }
    if *method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let shared = {
        let reads = reads.clone();
        locked(&reads.clone(), move |lease, facts| {
            ends_when_shared(&reads, lease, &facts)
                .map(|refused| refused.unwrap_or_else(|| StatusCode::NO_CONTENT.into_response()))
        })
        .await
    };
    if shared.status() != StatusCode::NO_CONTENT {
        return shared;
    }
    let value = match json_body(body, 16 * 1024).await {
        Ok(value) => value,
        Err(refusal) => return refusal,
    };
    let Some(pair) = bot_link::pair(&value) else {
        return error(
            StatusCode::BAD_REQUEST,
            "send { computer: { id, name }, name }",
        );
    };
    if !pair.has_kind {
        return error(
            StatusCode::BAD_REQUEST,
            "send { computer: { id, name }, name, kind: \"computer\" | \"server\" }: say what kind of place is asking.",
        );
    }
    if pair.invite {
        return forbidden("Only My Cloud makes a one-time pairing for a server.");
    }
    let Some(sessions) = reads.app.desktop.session_authority() else {
        return error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED);
    };
    let by = match sessions.write_admin_session(headers) {
        Ok(Some(by)) => by,
        _ => return forbidden("Only this place's owner can link their computer to it."),
    };
    let environment = reads.app.desktop.environment_id().to_owned();
    let live = reads.link.clone();
    locked(reads, move |lease, facts| {
        if let Some(refused) = (!facts.single).then(|| forbidden(NOT_OWN)) {
            return Ok(refused);
        }
        let current = match &facts.state {
            Read::Unserved => return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)),
            Read::Off if facts.present => return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED)),
            Read::Off => None,
            Read::Link(state) => Some(state),
        };
        if let Some(state) = current {
            if bot_link::asks(state, &bot_link::peer_key(&pair.computer_id)) {
                return Ok(error(
                    StatusCode::CONFLICT,
                    "This place is linked to that place already, from its own side.",
                ));
            }
            if state["role"] == "dialer" {
                return Ok(error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED));
            }
        }
        let (token, id) = sessions.issue_link(
            &format!("Bot link · {}", pair.computer_name),
            &pair.computer_id,
            &by,
        )?;
        let paired = bot_link::link_pair(
            current,
            (&environment, &pair.name),
            &id,
            (&pair.computer_id, &pair.computer_name),
            pair.kind.as_deref(),
            now_ms()?,
        );
        let Paired::Done { state, replaced } = paired else {
            sessions.revoke_link(&id)?;
            return Ok(error(StatusCode::CONFLICT, "This Cloud already links as many computers as it can. Turn the link off on one of them first."));
        };
        if let Err(cause) = store(lease, Some(&state)) {
            let _ = sessions.revoke_link(&id);
            return Err(cause);
        }
        if let Some(replaced) = replaced {
            sessions.revoke_link(&replaced)?;
            live.wake();
        }
        Ok(Json(json!({"token": token, "place": {"id": environment, "name": pair.name}})).into_response())
    })
    .await
}

/// The link's own sign-in asks to exchange or to move a file.
async fn linked(
    reads: &Reads,
    session: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let kept = reads.clone();
    let own = session.clone();
    let answer = locked(reads, move |lease, facts| {
        let state = match &facts.state {
            Read::Unserved => return Ok(error(StatusCode::SERVICE_UNAVAILABLE, TRY_LATER)),
            Read::Off => return Ok(forbidden(LINK_OFF)),
            Read::Link(state) => state,
        };
        if bot_link::peer_of_session(state, &own).is_none() {
            return Ok(forbidden(LINK_OFF));
        }
        ends_when_shared(&kept, lease, &facts)
            .map(|refused| refused.unwrap_or_else(|| StatusCode::NO_CONTENT.into_response()))
    })
    .await;
    if answer.status() != StatusCode::NO_CONTENT {
        return answer;
    }
    if uri.path() == "/api/bot-link/file" {
        return super::bot_link_file::serve(reads, session, method, &uri, body).await;
    }
    if method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    super::bot_link_sync::exchange(reads, session, headers, body).await
}

pub(super) async fn serve(
    State(reads): State<Reads>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    link: Option<Extension<LinkSession>>,
    body: Body,
) -> Response {
    let path = uri.path().to_owned();
    let mut response = if let Some(Extension(LinkSession(session))) = link {
        linked(&reads, session, method, uri, headers, body).await
    } else {
        let phone =
            match super::move_state::authorize(&reads, &headers, &method, companion.is_some()) {
                Ok(phone) => phone,
                Err(refusal) => return *refusal,
            };
        match path.as_str() {
            "/api/bot-link/dial" => {
                forbidden("Only a server of the person's own links My Cloud this way.")
            }
            "/api/bot-link/commands" => forbidden(
                "Only a server or a Cloud of the person's own keeps which places may run commands on it.",
            ),
            "/api/bot-link/pair" => pair(&reads, &headers, phone, &method, &uri, body).await,
            "/api/bot-link" | "/api/bot-link/bots" => {
                let asked = method.clone();
                let path = path.clone();
                let facts = locked_facts(&reads).await;
                match facts {
                    Ok(Some(facts)) => route(&reads, &facts, &path, phone, &asked, body).await,
                    Ok(None) => error(StatusCode::NOT_IMPLEMENTED, NOT_SERVED),
                    Err(refusal) => refusal,
                }
            }
            "/api/bot-link/sync" | "/api/bot-link/file" => forbidden(LINK_OFF),
            _ => (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("no route: {method} {path}")})),
            )
                .into_response(),
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn locked_facts(reads: &Reads) -> Result<Option<Facts>, Response> {
    let lease = reads.lease.clone().lock_owned().await;
    let asked = reads.clone();
    match tokio::task::spawn_blocking(move || facts(&asked, &lease)).await {
        Ok(Ok(facts)) if matches!(facts.state, Read::Unserved) => Ok(None),
        Ok(Ok(facts)) => Ok(Some(facts)),
        _ => Err(unavailable()),
    }
}

async fn route(
    reads: &Reads,
    facts: &Facts,
    path: &str,
    phone: bool,
    method: &Method,
    body: Body,
) -> Response {
    match path {
        "/api/bot-link/bots" => {
            if phone {
                return forbidden("Only the app on this computer lists its other places' bots.");
            }
            if *method != Method::GET {
                return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
            }
            let bots = match &facts.state {
                Read::Link(state) => bot_link::bots(state, &|key| facts.live.online(key)),
                _ => Vec::new(),
            };
            Json(json!({"bots": bots})).into_response()
        }
        _ => {
            if phone {
                return forbidden(
                    "Only the app on this computer can turn the link to the Cloud on or off.",
                );
            }
            match *method {
                Method::GET => status(facts),
                Method::PUT => switch(reads, body).await,
                _ => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
            }
        }
    }
}
