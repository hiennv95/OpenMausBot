mod pairing;
mod withheld;

use super::{DirectSession, Event, Peer, Registry, State, StreamId};
pub use crate::companion::{DATA_MESSAGE_BODY_LIMIT, MESSAGE_BODY_ERROR, MESSAGE_BODY_LIMIT};
use crate::devices::DeviceRoute;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use hyper::{
    body::{Body as _, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::json;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    convert::Infallible,
    future::poll_fn,
    io::ErrorKind,
    ops::Bound::{Excluded, Unbounded},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf, duplex},
    sync::watch,
    task::JoinHandle,
};
use tower::ServiceExt;

const PIPE_BYTES: usize = 8192;
const SESSION_PENDING_BYTES: usize = 512 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const PRESENCE_BODY_LIMIT: usize = 4096;

#[derive(Clone)]
pub struct CompanionRead(());

#[derive(Clone)]
pub struct CompanionDevice(pub String);

impl CompanionDevice {
    pub fn id(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct CompanionRoomTask(String);

impl CompanionRoomTask {
    pub fn device(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct CompanionThreadRead(());

#[derive(Clone)]
pub struct CompanionThreadMetadata(());

#[derive(Clone)]
pub struct CompanionBranch(());

#[derive(Clone)]
pub struct CompanionEdit(());

#[derive(Clone)]
pub struct CompanionSend(());

#[derive(Clone)]
pub struct CompanionStop(());

#[derive(Clone)]
pub struct CompanionQueue(());

#[derive(Clone)]
pub struct CompanionApproval(());

#[derive(Clone)]
pub struct CompanionUpload(pub ());

#[derive(Clone)]
pub struct CompanionUploadGrant {
    state: Arc<State>,
    identity: watch::Sender<Peer>,
    method: Method,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
}

impl CompanionUploadGrant {
    pub fn is_authorized(&self) -> bool {
        self.check().is_ok()
    }

    fn check(&self) -> Result<(), Denial> {
        authorize(
            &self.state,
            &self.identity,
            &self.method,
            &self.uri,
            &self.headers,
        )
        .map(|_| ())
    }
}

pub const UPLOAD_BODY_LIMIT: usize = 100 * 1024 * 1024 + 64 * 1024;

#[derive(Clone)]
pub struct CompanionPresence(());

enum Route {
    Health,
    Pair,
    Endpoints(DeviceRoute),
    Read,
    ThreadRead,
    RoomTask(String),
    ThreadMetadata,
    Branch,
    Edit,
    Send,
    Stop,
    Queue,
    Approval,
    Compat,
    Upload,
    Presence,
}

const COMPAT_BODY_MAX: usize = 1024 * 1024;

fn inbox_line_route(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/inbox/") else {
        return false;
    };
    let mut segments = rest.split('/');
    let (Some(id), Some(action), None) = (segments.next(), segments.next(), segments.next()) else {
        return false;
    };
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && matches!(action, "read" | "unread" | "done")
}

pub use crate::companion::scrub;

pub async fn serve(mut session: DirectSession, app: Router, mut stopping: watch::Receiver<()>) {
    let mut streams: BTreeMap<StreamId, Pipe> = BTreeMap::new();
    let mut output = [0; PIPE_BYTES];
    let mut last_polled = None;
    while !session.is_closed() {
        tokio::select! {
            _ = stopping.changed() => {
                session.shutdown().await;
                return;
            }
            input = session.wait() => match session.handle(input).await {
                Some(Event::Opened(id)) => {
                    let mut pipe = Pipe::new(app.clone(), Arc::clone(&session.state), session._identity.clone());
                    session.accept(id).await;
                    pipe.read_limit = session.mux.writable(id);
                    streams.insert(id, pipe);
                }
                Some(Event::Reset(id)) => { streams.remove(&id); }
                Some(Event::Stream { id, data, ended, .. }) => {
                    let allocated = streams.values().map(|stream| stream.input.capacity()).sum::<usize>();
                    let Some(stream) = streams.get_mut(&id) else { continue };
                    let max = SESSION_PENDING_BYTES.saturating_sub(allocated - stream.input.capacity());
                    if !stream.enqueue(&data, max) {
                        streams.remove(&id);
                        session.reset(id).await;
                    } else {
                        stream.input_ended |= ended;
                        if stream.input_closed && stream.output_closed {
                            streams.remove(&id);
                        } else {
                            stream.read_limit = session.mux.writable(id);
                        }
                    }
                }
                None => {}
            },
            (id, io) = poll_fn(|cx| poll_pipes(&mut streams, last_polled, &mut output, cx)) => {
                last_polled = Some(id);
                match io {
                Io::Wrote(length) => {
                    session.consumed(id, length as u32).await;
                }
                Io::Read(length) => {
                    if session.write(id, &output[..length]).await != length {
                        streams.remove(&id);
                        session.reset(id).await;
                    } else {
                        streams.get_mut(&id).expect("stream just polled").read_limit = session.mux.writable(id);
                    }
                }
                Io::OutputClosed => {
                    session.finish(id).await;
                    if streams[&id].input_closed {
                        streams.remove(&id);
                    }
                }
                Io::InputClosed => {
                    if streams[&id].output_closed {
                        streams.remove(&id);
                    }
                }
                Io::Fault => {
                    streams.remove(&id);
                    session.reset(id).await;
                }
                }
            },
        }
    }
}

struct Pipe {
    socket: DuplexStream,
    handler: Option<JoinHandle<bool>>,
    input: Vec<u8>,
    offset: usize,
    input_ended: bool,
    input_closed: bool,
    output_closed: bool,
    read_limit: usize,
}

impl Pipe {
    fn new(app: Router, state: Arc<State>, identity: watch::Sender<Peer>) -> Self {
        let (socket, server) = duplex(PIPE_BYTES);
        let handler = tokio::spawn(async move {
            let server = crate::write_deadline::WriteDeadline::new(server);
            let service = service_fn(move |request| {
                request_for_device(app.clone(), Arc::clone(&state), identity.clone(), request)
            });
            http1::Builder::new()
                .half_close(true)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .max_buf_size(16 * 1024)
                .serve_connection(TokioIo::new(server), service)
                .await
                .is_err_and(|error| {
                    std::error::Error::source(&error)
                        .and_then(|cause| cause.downcast_ref::<std::io::Error>())
                        .is_some_and(|cause| cause.kind() == ErrorKind::TimedOut)
                })
        });
        Self {
            socket,
            handler: Some(handler),
            input: Vec::new(),
            offset: 0,
            input_ended: false,
            input_closed: false,
            output_closed: false,
            read_limit: 0,
        }
    }

    fn enqueue(&mut self, bytes: &[u8], max: usize) -> bool {
        if self.input_closed || bytes.is_empty() {
            return true;
        }
        let pending = self.input.len() - self.offset;
        let needed = pending + bytes.len();
        if needed > max {
            return false;
        }
        if self.input.len() + bytes.len() > self.input.capacity() {
            self.input.copy_within(self.offset.., 0);
            self.input.truncate(pending);
            self.offset = 0;
            if needed > self.input.capacity() {
                let capacity = needed.max(self.input.capacity() * 2).min(max);
                self.input.reserve_exact(capacity - pending);
            }
        }
        self.input.extend_from_slice(bytes);
        true
    }

    fn poll(&mut self, output: &mut [u8], cx: &mut Context<'_>) -> Poll<Io> {
        if let Some(handler) = self.handler.as_mut()
            && let Poll::Ready(result) = Pin::new(handler).poll(cx)
        {
            self.handler = None;
            if !matches!(result, Ok(false)) {
                return Poll::Ready(Io::Fault);
            }
        }
        if self.offset < self.input.len() {
            match Pin::new(&mut self.socket).poll_write(cx, &self.input[self.offset..]) {
                Poll::Ready(Ok(length)) if length > 0 => {
                    self.offset += length;
                    if self.offset == self.input.len() {
                        self.input = Vec::new();
                        self.offset = 0;
                    }
                    return Poll::Ready(Io::Wrote(length));
                }
                Poll::Ready(Err(error)) if error.kind() == ErrorKind::BrokenPipe => {
                    self.input = Vec::new();
                    self.offset = 0;
                    self.input_closed = true;
                    return Poll::Ready(Io::InputClosed);
                }
                Poll::Ready(_) => return Poll::Ready(Io::Fault),
                Poll::Pending => {}
            }
        } else if self.input_ended && !self.input_closed {
            match Pin::new(&mut self.socket).poll_shutdown(cx) {
                Poll::Ready(Ok(())) => {
                    self.input_closed = true;
                    return Poll::Ready(Io::InputClosed);
                }
                Poll::Ready(Err(_)) => return Poll::Ready(Io::Fault),
                Poll::Pending => {}
            }
        }
        let size = self.read_limit.min(output.len());
        if size != 0 && !self.output_closed {
            let mut output = ReadBuf::new(&mut output[..size]);
            match Pin::new(&mut self.socket).poll_read(cx, &mut output) {
                Poll::Ready(Ok(())) if output.filled().is_empty() => {
                    self.output_closed = true;
                    return Poll::Ready(Io::OutputClosed);
                }
                Poll::Ready(Ok(())) => return Poll::Ready(Io::Read(output.filled().len())),
                Poll::Ready(Err(_)) => return Poll::Ready(Io::Fault),
                Poll::Pending => {}
            }
        }
        Poll::Pending
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if let Some(handler) = &self.handler {
            handler.abort();
        }
    }
}

enum Io {
    Wrote(usize),
    Read(usize),
    InputClosed,
    OutputClosed,
    Fault,
}

fn poll_pipes(
    streams: &mut BTreeMap<StreamId, Pipe>,
    after: Option<StreamId>,
    output: &mut [u8],
    cx: &mut Context<'_>,
) -> Poll<(StreamId, Io)> {
    if let Some(after) = after {
        for (id, stream) in streams.range_mut((Excluded(after), Unbounded)) {
            if let Poll::Ready(io) = stream.poll(output, cx) {
                return Poll::Ready((*id, io));
            }
        }
    }
    let end = after.map_or(Unbounded, std::ops::Bound::Included);
    for (id, stream) in streams.range_mut((Unbounded, end)) {
        if let Poll::Ready(io) = stream.poll(output, cx) {
            return Poll::Ready((*id, io));
        }
    }
    Poll::Pending
}

async fn request_for_device(
    app: Router,
    state: Arc<State>,
    identity: watch::Sender<Peer>,
    request: Request<Incoming>,
) -> Result<Response, Infallible> {
    let file_download = message_file_route(request.method(), request.uri().path());
    let deadline = headers_deadline(request.uri().path());
    let mut response =
        match tokio::time::timeout(deadline, forward(app, &state, &identity, request)).await {
            Ok(Ok(response)) => withheld::for_phone(response, file_download).await,
            Ok(Err((status, message))) => {
                (status, Json(json!({ "error": message }))).into_response()
            }
            Err(_) => (
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({ "error": "OpenMausBot did not respond" })),
            )
                .into_response(),
        };
    let headers = response.headers_mut();
    let cache = if headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/event-stream"))
    {
        "private, no-store, no-transform"
    } else {
        "private, no-store"
    };
    for (name, value) in [
        ("cache-control", cache),
        ("cdn-cache-control", "no-store"),
        ("cloudflare-cdn-cache-control", "no-store"),
        ("pragma", "no-cache"),
        ("vary", "Authorization"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    Ok(response)
}

async fn forward(
    app: Router,
    state: &Arc<State>,
    identity: &watch::Sender<Peer>,
    request: Request<Incoming>,
) -> Result<Response, Denial> {
    let (route, device) = authorize(
        state,
        identity,
        request.method(),
        request.uri(),
        request.headers(),
    )?;
    let (mut parts, incoming) = request.into_parts();
    let mut forwarded = axum::http::HeaderMap::new();
    for name in ["last-event-id", "accept"] {
        if let Some(value) = parts.headers.remove(name) {
            forwarded.insert(name, value);
        }
    }
    if attachment_name(parts.uri.path()).is_some()
        && let Some(range) = parts.headers.get(header::RANGE).and_then(single_range)
    {
        forwarded.insert(header::RANGE, range);
    }
    parts.extensions.clear();
    let extended = matches!(route, Route::Send | Route::Edit);
    let _large_body = if extended
        && incoming
            .size_hint()
            .upper()
            .is_none_or(|bytes| bytes > MESSAGE_BODY_LIMIT as u64)
    {
        Some(state.large_chat_bodies.try_acquire().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Cow::Borrowed("workspace write in progress"),
            )
        })?)
    } else {
        None
    };
    let body_limit = if matches!(route, Route::Presence) {
        PRESENCE_BODY_LIMIT
    } else if extended {
        DATA_MESSAGE_BODY_LIMIT
    } else {
        MESSAGE_BODY_LIMIT
    };
    let body = match route {
        Route::Pair => return Ok(pairing::pair(state, identity, parts, incoming).await),
        Route::Endpoints(routes) => return Ok(Json(state.endpoint_list(routes)).into_response()),
        Route::Upload => {
            return forward_upload(
                app,
                state.clone(),
                identity.clone(),
                Request::from_parts(parts, Body::new(incoming)),
            )
            .await;
        }
        Route::Send
        | Route::Stop
        | Route::Queue
        | Route::Approval
        | Route::ThreadRead
        | Route::RoomTask(_)
        | Route::ThreadMetadata
        | Route::Branch
        | Route::Edit
        | Route::Presence => {
            let bytes =
                tokio::time::timeout(REQUEST_TIMEOUT, to_bytes(Body::new(incoming), body_limit))
                    .await
                    .map_err(|_| {
                        (
                            StatusCode::REQUEST_TIMEOUT,
                            Cow::Borrowed("request timed out"),
                        )
                    })?
                    .map_err(|_| match route {
                        Route::Stop
                        | Route::Queue
                        | Route::Approval
                        | Route::ThreadRead
                        | Route::RoomTask(_)
                        | Route::ThreadMetadata
                        | Route::Branch
                        | Route::Edit
                        | Route::Presence => (
                            StatusCode::PAYLOAD_TOO_LARGE,
                            Cow::Borrowed("body too large"),
                        ),
                        _ => (StatusCode::BAD_REQUEST, Cow::Borrowed(MESSAGE_BODY_ERROR)),
                    })?;
            authorize(state, identity, &parts.method, &parts.uri, &parts.headers)?;
            if let Some(value) = parts.headers.remove(header::CONTENT_TYPE) {
                forwarded.insert(header::CONTENT_TYPE, value);
            }
            match route {
                Route::RoomTask(device) => {
                    parts.extensions.insert(CompanionRoomTask(device));
                }
                Route::ThreadRead => {
                    parts.extensions.insert(CompanionThreadRead(()));
                }
                Route::Edit => {
                    parts.extensions.insert(CompanionEdit(()));
                }
                Route::Branch => {
                    parts.extensions.insert(CompanionBranch(()));
                }
                Route::ThreadMetadata => {
                    parts.extensions.insert(CompanionThreadMetadata(()));
                }
                Route::Stop => {
                    parts.extensions.insert(CompanionStop(()));
                }
                Route::Queue => {
                    parts.extensions.insert(CompanionQueue(()));
                }
                Route::Approval => {
                    parts.extensions.insert(CompanionApproval(()));
                }
                Route::Presence => {
                    parts.extensions.insert(CompanionPresence(()));
                }
                _ => {
                    parts.extensions.insert(CompanionSend(()));
                }
            }
            Body::from(bytes)
        }
        Route::Read => {
            parts.extensions.insert(CompanionRead(()));
            Body::empty()
        }
        Route::Compat => {
            let bytes = tokio::time::timeout(
                REQUEST_TIMEOUT,
                to_bytes(Body::new(incoming), COMPAT_BODY_MAX),
            )
            .await
            .map_err(|_| {
                (
                    StatusCode::REQUEST_TIMEOUT,
                    Cow::Borrowed("request timed out"),
                )
            })?
            .map_err(|_| {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Cow::Borrowed("body too large"),
                )
            })?;
            authorize(state, identity, &parts.method, &parts.uri, &parts.headers)?;
            if let Some(value) = parts.headers.remove(header::CONTENT_TYPE) {
                forwarded.insert(header::CONTENT_TYPE, value);
            }
            parts.extensions.insert(CompanionRead(()));
            if let Some(device) = device {
                parts.extensions.insert(CompanionDevice(device));
            }
            Body::from(bytes)
        }
        Route::Health => Body::empty(),
    };
    parts.headers = forwarded;
    let response = app.oneshot(Request::from_parts(parts, body)).await;
    match response {
        Ok(response) => Ok(response),
        Err(impossible) => match impossible {},
    }
}

async fn forward_upload(
    app: Router,
    state: Arc<State>,
    identity: watch::Sender<Peer>,
    request: Request<Body>,
) -> Result<Response, Denial> {
    let (mut parts, body) = request.into_parts();
    let (_, device) = authorize(&state, &identity, &parts.method, &parts.uri, &parts.headers)?;
    let grant = CompanionUploadGrant {
        state,
        identity,
        method: parts.method.clone(),
        uri: parts.uri.clone(),
        headers: parts.headers.clone(),
    };
    let mut headers = axum::http::HeaderMap::new();
    for name in [header::CONTENT_TYPE, header::CONTENT_LENGTH] {
        if let Some(value) = parts.headers.remove(&name) {
            headers.insert(name, value);
        }
    }
    parts.headers = headers;
    parts.extensions.clear();
    parts.extensions.insert(CompanionUpload(()));
    parts.extensions.insert(grant.clone());
    if let Some(device) = device {
        parts.extensions.insert(CompanionDevice(device));
    }
    let body = upload_body(body, grant.clone());
    let response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        app.oneshot(Request::from_parts(parts, body)),
    )
    .await
    .map_err(|_| {
        (
            StatusCode::REQUEST_TIMEOUT,
            Cow::Borrowed("request timed out"),
        )
    })?;
    grant.check()?;
    match response {
        Ok(response) => Ok(response),
        Err(impossible) => match impossible {},
    }
}

fn upload_body(body: Body, grant: CompanionUploadGrant) -> Body {
    use futures_util::StreamExt;

    Body::from_stream(futures_util::stream::try_unfold(
        (body.into_data_stream(), grant, 0usize),
        |(mut stream, grant, mut received)| async move {
            let check = || {
                grant.check().map_err(|(_, message)| {
                    std::io::Error::new(ErrorKind::PermissionDenied, message.into_owned())
                })
            };
            check()?;
            let chunk = stream.next().await;
            check()?;
            let Some(chunk) = chunk else {
                return Ok::<_, std::io::Error>(None);
            };
            let chunk = chunk.map_err(std::io::Error::other)?;
            received = received.saturating_add(chunk.len());
            if received > UPLOAD_BODY_LIMIT {
                return Err(std::io::Error::new(
                    ErrorKind::FileTooLarge,
                    "body too large",
                ));
            }
            Ok(Some((chunk, (stream, grant, received))))
        },
    ))
}

type Denial = (StatusCode, Cow<'static, str>);

fn resource_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Pinned Companion's `ALLOWED` entries for the Vault, saved logins, command rules and secret cards (0.1.213,
/// `companion/src/routes.ts`). Security invariant: a phone reaches no other Vault or login route, and never lists
/// saved logins.
pub fn secrets_route(method: &Method, path: &str) -> bool {
    let uuid = |id: &str| {
        id.len() == 36
            && id.bytes().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            })
    };
    let bot_item = |collection: &str| {
        path.strip_prefix("/api/bots/")
            .and_then(|rest| rest.split_once(collection))
    };
    match *method {
        Method::GET => {
            path == "/api/vault" || resource_route(path, "/api/bots/", "/command-allowlist")
        }
        Method::POST => {
            matches!(path, "/api/vault/secrets" | "/api/logins")
                || resource_route(path, "/api/bots/", "/command-allowlist")
                || bot_item("/secret-cards/").is_some_and(|(bot, rest)| {
                    resource_id(bot)
                        && rest.split_once('/').is_some_and(|(card, action)| {
                            resource_id(card)
                                && matches!(action, "provide" | "save" | "resume" | "dismiss")
                        })
                })
        }
        Method::PATCH | Method::DELETE => {
            path.strip_prefix("/api/vault/secrets/").is_some_and(uuid)
                || path.strip_prefix("/api/logins/").is_some_and(uuid)
                || (*method == Method::DELETE
                    && bot_item("/command-allowlist/")
                        .is_some_and(|(bot, rule)| resource_id(bot) && resource_id(rule)))
        }
        _ => false,
    }
}

/// Pinned Companion's `ALLOWED` entries for a bot's memory, its skills and its Bot API, and for what bots learned into About
/// me. Tidying a bot's memory, opening its folder and a key that acts as the owner stay on the computer.
pub fn bot_tools_route(method: &Method, path: &str) -> bool {
    let bot = |tail: &str| resource_route(path, "/api/bots/", tail);
    match *method {
        Method::GET => {
            path == "/api/profile/learned"
                || path == "/api/skill-burgers"
                || burger_route(path)
                || [
                    "/memory",
                    "/memory/capacity",
                    "/memory/file",
                    "/memory/journal",
                    "/memory/upkeep",
                    "/skills",
                    "/bot-api",
                ]
                .iter()
                .any(|tail| bot(tail))
        }
        Method::PUT => bot("/memory/file") || bot("/skills-library"),
        Method::POST => {
            ["/skills", "/skill-template", "/bot-api", "/bot-api/new-key"]
                .iter()
                .any(|tail| bot(tail))
                || resource_route(path, "/api/profile/learned/", "/remove")
                || path
                    .strip_suffix("/revert")
                    .is_some_and(|path| item_route(path, "/api/bots/", "/memory/journal/"))
        }
        Method::DELETE if burger_route(path) => true,
        Method::PATCH | Method::DELETE => item_route(path, "/api/bots/", "/skills/"),
        _ => false,
    }
}

/// `/api/skill-burgers/<name>`: lowercase letters and digits with single hyphens between them.
fn burger_route(path: &str) -> bool {
    path.strip_prefix("/api/skill-burgers/")
        .is_some_and(|name| {
            name.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        })
}

fn resource_route(path: &str, prefix: &str, action: &str) -> bool {
    path.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(action))
        .is_some_and(resource_id)
}

fn item_route(path: &str, prefix: &str, collection: &str) -> bool {
    path.strip_prefix(prefix)
        .and_then(|path| path.split_once(collection))
        .is_some_and(|(bot, item)| resource_id(bot) && resource_id(item))
}

/// A `bytes=` range in its one canonical shape; pinned Companion serves the whole file for any other.
fn single_range(value: &axum::http::HeaderValue) -> Option<axum::http::HeaderValue> {
    let range = value.to_str().ok()?.trim();
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    [start, end]
        .iter()
        .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| axum::http::HeaderValue::from_str(range).ok())
        .flatten()
}

fn attachment_name(path: &str) -> Option<&str> {
    path.strip_prefix("/api/attachments/")
        .filter(|name| !name.contains('/'))
}

fn attachment_stem(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    let (stem, extension) = (&name[..dot], &name[dot + 1..]);
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    Some((stem, extension))
}

fn attachment_download(path: &str) -> bool {
    let Some(name) = attachment_name(path) else {
        return false;
    };
    attachment_stem(name).is_some_and(|(_, extension)| {
        ["png", "jpg", "jpeg", "gif", "webp", "mp3", "wav"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn attachment_delete(path: &str) -> bool {
    let Some(name) = attachment_name(path) else {
        return false;
    };
    attachment_stem(name).is_some_and(|(_, extension)| {
        !extension.is_empty()
            && extension.len() <= 10
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn message_file_route(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && path
            .strip_suffix("/file")
            .is_some_and(|path| item_route(path, "/api/threads/", "/messages/"))
}

/// How long pinned Companion (0.1.213, `proxyHeadersTimeoutMs`) waits for response headers, body upload included.
fn headers_deadline(path: &str) -> Duration {
    let segments: Vec<&str> = path.split('/').collect();
    let instance = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    };
    let seconds = match segments.as_slice() {
        ["", "api", "bots", bot, "secret-cards", card, "provide"]
            if resource_id(bot) && resource_id(card) =>
        {
            105
        }
        ["", "api", "instances", id, "install"] if instance(id) => 11 * 60,
        ["", "api", "instances", id, "auth", "complete"] if instance(id) => 105,
        ["", "api", "tts", "voice-memo"] => 105,
        _ => 30,
    };
    Duration::from_secs(seconds)
}

fn task_action_route(path: &str, action: &str) -> bool {
    path.strip_suffix(action)
        .is_some_and(|path| item_route(path, "/api/bots/", "/tasks/"))
}

/// Pinned Companion's connected-apps paths: the Apps page, a bot's Connect and Sign in cards and its Slack link.
fn connected_apps_route(method: &Method, path: &str) -> bool {
    let card = |collection: &str, actions: &[&str]| {
        path.rsplit_once('/').is_some_and(|(card, action)| {
            actions.contains(&action) && item_route(card, "/api/bots/", collection)
        })
    };
    let users = matches!(
        path,
        "/api/connectors/composio-users" | "/api/connectors/composio-users/organizations"
    );
    match *method {
        Method::GET => {
            users
                || matches!(
                    path,
                    "/api/connectors" | "/api/connectors/catalog" | "/api/connectors/connected"
                )
                || resource_route(path, "/api/bots/", "/slack-management")
                || card("/connector-cards/", &["status"])
        }
        Method::POST => {
            users
                || path == "/api/connectors/composio-users/refresh"
                || resource_route(path, "/api/connectors/", "/authorize")
                || card("/connector-cards/", &["authorize", "resume", "dismiss"])
                || card("/sign-in-cards/", &["done", "cancel"])
        }
        Method::DELETE => item_route(path, "/api/connectors/", "/accounts/"),
        _ => false,
    }
}

fn reaction_route(path: &str) -> bool {
    path.strip_suffix("/reactions")
        .is_some_and(|path| item_route(path, "/api/threads/", "/messages/"))
}

fn routine_run_route(path: &str) -> bool {
    path.strip_prefix("/api/routine-runs/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(run, action)| resource_id(run) && matches!(action, "cancel" | "seen"))
}

fn collection_item(path: &str, collection: &str) -> bool {
    path.strip_prefix(collection)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(resource_id)
}

/// Pinned Companion's `/^\/api\/home-widgets\/hw[A-Za-z0-9]{6,32}$/`.
fn home_widget_route(path: &str) -> bool {
    path.strip_prefix("/api/home-widgets/hw")
        .is_some_and(|rest| {
            (6..=32).contains(&rest.len()) && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn phone_job_route(path: &str) -> bool {
    path.strip_prefix("/api/phones/self/jobs/")
        .and_then(|rest| rest.rsplit_once('/'))
        .is_some_and(|(job, action)| resource_id(job) && matches!(action, "lease" | "result"))
}

fn transcript_route(path: &str) -> bool {
    let Some(path) = path.strip_prefix("/api/threads/") else {
        return false;
    };
    let mut segments = path.split('/');
    match (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) {
        (Some(thread), Some("messages"), None, None, None) => resource_id(thread),
        (Some(thread), Some("messages"), Some(message), Some("image" | "tool"), None) => {
            resource_id(thread) && resource_id(message)
        }
        _ => false,
    }
}

/// Node Companion's explained denials for families that a phone can never reach.
fn host_only(path: &str) -> Option<&'static str> {
    let family = |prefix: &str| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    if family("/api/companion") || family("/api/devices") {
        Some("Remote access settings are managed on the host computer")
    } else if path == "/api/config" {
        Some("this setting is changed on your computer")
    } else if family("/api/local-computer") {
        Some("the Local VM is set up on your computer")
    } else if family("/api/webhooks") {
        Some("webhooks are set up on your computer")
    } else if family("/api/connectors") {
        Some("connected apps are set up on your computer")
    } else if family("/api/routines") {
        Some("this routine operation is only available on your computer")
    } else if family("/api/teams") {
        Some("teams are imported and exported on your computer")
    } else {
        None
    }
}

fn authorize(
    state: &State,
    identity: &watch::Sender<Peer>,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &axum::http::HeaderMap,
) -> Result<(Route, Option<String>), Denial> {
    let mut store = state.store.lock().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Cow::Borrowed("device registry unavailable"),
        )
    })?;
    authorize_locked(&mut store, identity, method, uri, headers)
}

fn authorize_locked(
    store: &mut Registry,
    identity: &watch::Sender<Peer>,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &axum::http::HeaderMap,
) -> Result<(Route, Option<String>), Denial> {
    let error = |status, message| (status, Cow::Borrowed(message));
    if uri.scheme().is_some() || uri.authority().is_some() || uri.path().starts_with("//") {
        return Err(error(StatusCode::BAD_REQUEST, "invalid request target"));
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "forbidden: cross-origin request",
        ));
    }

    let bearer = super::single_header(headers, header::AUTHORIZATION)
        .and_then(|value| str::from_utf8(value).ok())
        .and_then(|value| value.trim().split_once([' ', '\t']))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim());
    let authenticated = bearer.and_then(|token| store.devices.authenticate(token));
    let device_id = authenticated.as_ref().map(|device| device.id.clone());
    let peer = identity.borrow();
    let path = uri.path();
    let pair = *method == Method::POST && path == "/api/pair";
    let health = *method == Method::GET && path == "/api/health";
    if let Peer::Pairing { deadline } = &*peer
        && (!(pair || health) || *deadline <= tokio::time::Instant::now())
    {
        return Err(error(StatusCode::UNAUTHORIZED, "pair this phone first"));
    }
    if let Peer::Device { id, revoked } = &*peer
        && (revoked.has_changed().is_err() || authenticated.is_some_and(|other| other.id != **id))
    {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "this connection belongs to another device",
        ));
    }
    let route = if pair {
        Route::Pair
    } else if health {
        Route::Health
    } else {
        let Some(device) = authenticated else {
            return Err(error(
                StatusCode::UNAUTHORIZED,
                "pair this device from Remote access settings on the host computer",
            ));
        };
        match *method {
            Method::GET if path == "/api/companion/endpoints" => Route::Endpoints(device.routes),
            Method::GET
                if matches!(
                    path,
                    "/api/bots" | "/api/events" | "/api/inbox" | "/api/inbox/count" | "/api/search"
                ) || transcript_route(path)
                    || resource_route(path, "/api/threads/", "/goals")
                    || resource_route(path, "/api/threads/", "/export")
                    || resource_route(path, "/api/groups/", "/threads/summary") =>
            {
                Route::Read
            }
            Method::POST
                if resource_route(path, "/api/bots/", "/messages")
                    || resource_route(path, "/api/groups/", "/messages") =>
            {
                Route::Send
            }
            Method::POST
                if resource_route(path, "/api/groups/", "/tasks")
                    || resource_route(path, "/api/bots/", "/tasks")
                    || item_route(path, "/api/groups/", "/tasks/") =>
            {
                Route::RoomTask(device.id.clone())
            }
            Method::POST if resource_route(path, "/api/bots/", "/read") => Route::ThreadRead,
            Method::POST if path == "/api/presence/active" => Route::Presence,
            Method::POST
                if resource_route(path, "/api/bots/", "/interrupt")
                    || resource_route(path, "/api/groups/", "/interrupt") =>
            {
                Route::Stop
            }
            Method::POST
                if path
                    .strip_suffix("/edit")
                    .is_some_and(|path| item_route(path, "/api/bots/", "/messages/")) =>
            {
                Route::Edit
            }
            Method::POST if resource_route(path, "/api/bots/", "/active-branch") => Route::Branch,
            Method::PATCH if item_route(path, "/api/bots/", "/tasks/") => Route::ThreadMetadata,
            Method::DELETE
                if item_route(path, "/api/bots/", "/queue/")
                    || item_route(path, "/api/groups/", "/queue/") =>
            {
                Route::Queue
            }
            Method::POST
                if path.strip_suffix("/steer").is_some_and(|path| {
                    item_route(path, "/api/bots/", "/queue/")
                        || item_route(path, "/api/groups/", "/queue/")
                }) =>
            {
                Route::Queue
            }
            Method::POST
                if resource_route(path, "/api/bots/", "/respond")
                    || resource_route(path, "/api/threads/", "/respond") =>
            {
                Route::Approval
            }
            Method::GET
                if matches!(
                    path,
                    "/api/inbox"
                        | "/api/inbox/count"
                        | "/api/config"
                        | "/api/instances"
                        | "/api/instances/hidden"
                        | "/api/push/activity"
                        | "/api/push/device"
                        | "/api/phones/self"
                        | "/api/phones/self/jobs"
                        | "/api/limit-resets"
                        | "/api/live/call"
                        | "/api/attachment-storage"
                        | "/api/notifications"
                        | "/api/announcements"
                        | "/api/routines"
                        | "/api/calendar-calls"
                        | "/api/webhooks"
                        | "/api/app-triggers"
                        | "/api/app-triggers/events"
                        | "/api/usage"
                        | "/api/usage/insights"
                        | "/api/github/sign-in"
                        | "/api/published-apps"
                        | "/api/home-widgets"
                        | "/api/tts/voices"
                ) || connected_apps_route(method, path) =>
            {
                Route::Compat
            }
            Method::PATCH
                if collection_item(path, "/api/groups")
                    || resource_route(path, "/api/groups/", "/setup")
                    || item_route(path, "/api/groups/", "/tasks/") =>
            {
                Route::Compat
            }
            Method::DELETE if home_widget_route(path) => Route::Compat,
            Method::PATCH | Method::DELETE
                if collection_item(path, "/api/routines")
                    || collection_item(path, "/api/calendar-calls")
                    || collection_item(path, "/api/webhooks")
                    || collection_item(path, "/api/app-triggers") =>
            {
                Route::Compat
            }
            Method::DELETE if connected_apps_route(method, path) => Route::Compat,
            Method::PUT
                if matches!(
                    path,
                    "/api/config"
                        | "/api/push/activity"
                        | "/api/push/device"
                        | "/api/push/presence"
                        | "/api/phones/self"
                        | "/api/usage/caps"
                ) =>
            {
                Route::Compat
            }
            Method::DELETE
                if matches!(
                    path,
                    "/api/push/activity" | "/api/push/device" | "/api/phones/self"
                ) =>
            {
                Route::Compat
            }
            Method::POST
                if matches!(
                    path,
                    "/api/inbox/read-all"
                        | "/api/live/call/end"
                        | "/api/live/session"
                        | "/api/limit-resets/continue"
                        | "/api/attachment-storage"
                        | "/api/notifications/read-all"
                        | "/api/routines"
                        | "/api/calendar-calls"
                        | "/api/webhooks"
                        | "/api/app-triggers"
                        | "/api/draft-block"
                        | "/api/github/sign-in/start"
                        | "/api/github/sign-in/cancel"
                        | "/api/github/sign-in/token"
                        | "/api/github/sign-in/sign-out"
                        | "/api/groups"
                        | "/api/tts/prepare"
                        | "/api/tts/speak"
                ) || connected_apps_route(method, path)
                    || resource_route(path, "/api/app-triggers/", "/test")
                    || inbox_line_route(path)
                    || resource_route(path, "/api/groups/", "/holds")
                    || resource_route(path, "/api/groups/", "/read")
                    || resource_route(path, "/api/notifications/", "/read")
                    || resource_route(path, "/api/webhooks/", "/rotate")
                    || routine_run_route(path)
                    || task_action_route(path, "/forks")
                    || task_action_route(path, "/title")
                    || reaction_route(path)
                    || phone_job_route(path)
                    || message_file_route(method, path) =>
            {
                Route::Compat
            }
            _ if secrets_route(method, path) || bot_tools_route(method, path) => Route::Compat,
            Method::POST if path == "/api/attachments" || path == "/api/files" => Route::Upload,
            Method::DELETE if attachment_delete(path) => Route::Upload,
            Method::GET if attachment_download(path) => Route::Read,
            _ => {
                return Err(match host_only(path) {
                    Some(reason) => error(StatusCode::FORBIDDEN, reason),
                    None => (
                        StatusCode::NOT_FOUND,
                        Cow::Owned(format!("no route: {method} {path}")),
                    ),
                });
            }
        }
    };
    if !matches!(
        route,
        Route::Pair
            | Route::Send
            | Route::Stop
            | Route::Queue
            | Route::Approval
            | Route::ThreadRead
            | Route::RoomTask(_)
            | Route::ThreadMetadata
            | Route::Branch
            | Route::Edit
            | Route::Compat
            | Route::Upload
            | Route::Presence
    ) && (headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get(header::CONTENT_LENGTH)
            .is_some_and(|len| len.as_bytes() != b"0"))
    {
        return Err(error(StatusCode::BAD_REQUEST, "unexpected request body"));
    }
    if let Peer::Device { id, .. } = &*peer
        && authenticated.is_some()
    {
        store.confirm_device(id);
    }
    Ok((route, device_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test(start_paused = true)]
    async fn a_lost_pairing_receipt_expires_and_closes_only_its_own_sessions() {
        use super::super::{Endpoints, UNCONFIRMED_DEVICE_TIMEOUT, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let devices = DeviceStore::open(directory.path(), now).unwrap();
        let key = HostKey::from_private(&[1; 32]).unwrap();
        let (_, control) = router(
            key,
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let enroll = |name| {
            let mut store = control.0.store.lock().unwrap();
            let token = store.devices.open_pairing(now).unwrap().token().to_owned();
            let paired = store
                .devices
                .redeem_encrypted_pairing(&token, name, None, None, now)
                .unwrap()
                .receipt;
            let id = &paired.device.id;
            control.0.track_unconfirmed(&mut store, id);
            let (identity, _) = watch::channel(store.device_peer(id.clone()));
            (paired, identity)
        };

        let (unused, unused_peer) = enroll("Lost reply");
        let (used, used_peer) = enroll("Received reply");
        let snapshot = "/api/bots".parse().unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", used.token()).parse().unwrap(),
        );
        assert!(matches!(
            authorize(&control.0, &unused_peer, &Method::GET, &snapshot, &headers),
            Err((StatusCode::UNAUTHORIZED, _))
        ));
        assert!(matches!(
            authorize(&control.0, &used_peer, &Method::GET, &snapshot, &headers),
            Ok((Route::Read, _))
        ));

        tokio::time::sleep(UNCONFIRMED_DEVICE_TIMEOUT - Duration::from_millis(1)).await;
        {
            let store = control.0.store.lock().unwrap();
            assert!(store.devices.authenticate(unused.token()).is_some());
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
        {
            let store = control.0.store.lock().unwrap();
            assert!(store.devices.authenticate(unused.token()).is_none());
            assert!(store.devices.authenticate(used.token()).is_some());
            assert!(store.unconfirmed.is_empty());
        }
        assert!(
            matches!(&*unused_peer.borrow(), Peer::Device { revoked, .. } if revoked.has_changed().is_err())
        );
        assert!(
            matches!(&*used_peer.borrow(), Peer::Device { revoked, .. } if revoked.has_changed().is_ok())
        );
        drop(control);
        tokio::time::resume();
        let store = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match DeviceStore::open(directory.path(), now) {
                    Ok(opened) => return opened,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Err(error) => panic!("failed to reopen fixture device store: {error}"),
                }
            }
        })
        .await
        .expect("device store lock released after origin shutdown");
        assert!(store.authenticate(unused.token()).is_none());
        assert!(store.authenticate(used.token()).is_some());
    }

    #[tokio::test]
    async fn compat_routes_reach_the_fixture_through_noise() {
        use super::super::{Endpoints, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let mut devices = DeviceStore::open(directory.path(), now).unwrap();
        let code = devices.open_pairing(now).unwrap().token().to_owned();
        let paired = devices
            .redeem_encrypted_pairing(&code, "Phone", None, None, now)
            .unwrap()
            .receipt;
        let (_, control) = router(
            HostKey::from_private(&[1; 32]).unwrap(),
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let peer = control
            .0
            .store
            .lock()
            .unwrap()
            .device_peer(paired.device.id.clone());
        let (identity, _) = watch::channel(peer);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", paired.token()).parse().unwrap(),
        );
        let check = |method: &Method, path: &str| {
            let uri: axum::http::Uri = path.parse().unwrap();
            authorize(&control.0, &identity, method, &uri, &headers)
        };
        for path in ["/api/inbox", "/api/inbox/count"] {
            assert!(matches!(
                check(&Method::GET, path),
                Ok((Route::Read, Some(_)))
            ));
        }
        for (method, path) in [
            (Method::POST, "/api/inbox/read-all"),
            (Method::POST, "/api/inbox/news-1/read"),
            (Method::POST, "/api/inbox/news-1/unread"),
            (Method::POST, "/api/inbox/news-1/done"),
            (Method::GET, "/api/config"),
            (Method::PUT, "/api/config"),
            (Method::GET, "/api/instances"),
            (Method::GET, "/api/instances/hidden"),
            (Method::GET, "/api/push/activity"),
            (Method::PUT, "/api/push/activity"),
            (Method::DELETE, "/api/push/activity"),
            (Method::GET, "/api/limit-resets"),
            (Method::POST, "/api/limit-resets/continue"),
            (Method::GET, "/api/live/call"),
            (Method::POST, "/api/live/call/end"),
            (Method::POST, "/api/live/session"),
        ] {
            assert!(
                matches!(check(&method, path), Ok((Route::Compat, Some(_)))),
                "{method} {path} must forward to the fixture"
            );
        }
        for (method, path) in [
            (Method::POST, "/api/limit-resets/release"),
            (Method::POST, "/api/limit-resets/after-reset"),
            (Method::PATCH, "/api/live/settings"),
            (Method::POST, "/api/instances/openai-compat"),
            (Method::PUT, "/api/inbox"),
            (Method::POST, "/api/inbox/news-1/archive"),
        ] {
            assert!(
                matches!(check(&method, path), Err((StatusCode::NOT_FOUND, _))),
                "{method} {path} must stay closed to phones"
            );
        }
        for method in [Method::PATCH, Method::DELETE, Method::POST] {
            assert!(
                matches!(
                    check(&method, "/api/config"),
                    Err((StatusCode::FORBIDDEN, _))
                ),
                "{method} /api/config must stay on the computer"
            );
        }
        assert!(matches!(
            check(&Method::GET, "/api/inbox"),
            Ok((Route::Read, Some(id))) if id == paired.device.id
        ));
        let mut bare = axum::http::HeaderMap::new();
        bare.insert(header::HOST, "127.0.0.1:1".parse().unwrap());
        assert!(matches!(
            authorize(
                &control.0,
                &identity,
                &Method::GET,
                &"/api/inbox".parse().unwrap(),
                &bare
            ),
            Err((StatusCode::UNAUTHORIZED, _))
        ));
    }

    #[test]
    fn response_headers_wait_as_long_as_pinned_companion_waits() {
        for (path, seconds) in [
            ("/api/bots/b-1/messages", 30),
            ("/api/events", 30),
            ("/api/bots/b-1/secret-cards/c_2/provide", 105),
            ("/api/bots/b.1/secret-cards/c/provide", 30),
            ("/api/instances/claude.code-1/install", 660),
            ("/api/instances/x/auth/complete", 105),
            ("/api/instances/x/auth/start", 30),
            ("/api/tts/voice-memo", 105),
            ("/api/tts/voice-memo/x", 30),
        ] {
            assert_eq!(
                headers_deadline(path),
                Duration::from_secs(seconds),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn every_pinned_companion_route_is_open_refused_or_a_recorded_gap() {
        use super::super::{Endpoints, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};

        enum Node {
            Open,
            Gap(&'static str),
            Refused(u16),
        }
        use Node::{Gap, Open, Refused};
        // One request per entry of pinned Companion's ALLOWED list (0.1.213, companion/src/routes.ts), then requests
        // it refuses. A Gap is a route pinned Companion opens that this backend does not serve yet, named by the plan
        // item that owns it.
        const ROUTES: &[(&str, &str, Node)] = &[
            ("GET", "/api/config", Open),
            ("PUT", "/api/config", Open),
            ("POST", "/api/keys/test", Gap("A2")),
            ("GET", "/api/events", Open),
            ("GET", "/api/instances", Open),
            ("POST", "/api/instances/claude-1/claude-update", Gap("A2")),
            ("POST", "/api/instances/a.b/install", Gap("A2")),
            ("POST", "/api/instances/claude-1/auth/start", Gap("A2")),
            ("POST", "/api/instances/claude-1/auth/sign-out", Gap("A2")),
            ("GET", "/api/instances/claude-1/auth/status", Gap("A2")),
            ("GET", "/api/instances/hidden", Open),
            ("GET", "/api/instances/ollama", Gap("A2")),
            ("POST", "/api/instances/claude-accounts", Gap("A2")),
            ("POST", "/api/instances/openai-compat", Gap("A2")),
            ("POST", "/api/instances/claude-bedrock", Gap("A2")),
            ("PATCH", "/api/instances/claude-1/codex-endpoint", Gap("A2")),
            ("PATCH", "/api/instances/claude-1", Gap("A2")),
            ("DELETE", "/api/instances/.x", Gap("A2")),
            ("GET", "/api/team-map", Gap("E3")),
            ("GET", "/api/companion/endpoints", Open),
            ("GET", "/api/bots", Open),
            ("GET", "/api/bots?since=1", Open),
            ("POST", "/api/bots", Gap("B3")),
            ("GET", "/api/bot-presets", Gap("B3")),
            ("PATCH", "/api/bots/b1", Gap("B3")),
            ("DELETE", "/api/bots/b1", Gap("B3")),
            ("PUT", "/api/bots/order", Gap("B3")),
            ("POST", "/api/sidebar-sections", Gap("B3")),
            ("PATCH", "/api/sidebar-sections", Gap("B3")),
            ("PUT", "/api/sidebar-sections/order", Gap("B3")),
            ("POST", "/api/bots/b1/messages", Open),
            ("POST", "/api/suggested-reply", Gap("D2")),
            ("GET", "/api/suggested-reply", Gap("D2")),
            ("PATCH", "/api/bots/b1/cards/c1", Gap("D2")),
            ("POST", "/api/bots/b1/respond", Open),
            ("POST", "/api/bots/b1/interrupt", Open),
            ("GET", "/api/bursts/u1", Gap("D2")),
            ("POST", "/api/bursts/u1/retry", Gap("D2")),
            ("POST", "/api/check-backs/k1/cancel", Gap("D2")),
            ("DELETE", "/api/bots/b1/saved-steps/s1", Gap("E4")),
            ("POST", "/api/email-draft", Gap("E7")),
            ("POST", "/api/draft-block", Open),
            ("POST", "/api/bots/b1/turns/t1/put-back-files", Gap("D2")),
            ("DELETE", "/api/bots/b1/queue/q1", Open),
            ("POST", "/api/bots/b1/queue/q1/steer", Open),
            ("POST", "/api/bots/b1/read", Open),
            ("POST", "/api/bots/b1/always-allow", Gap("D2")),
            ("POST", "/api/bots/b1/messages/m1/edit", Open),
            ("POST", "/api/bots/b1/secret-cards/s1/provide", Open),
            ("POST", "/api/bots/b1/secret-cards/s1/save", Open),
            ("POST", "/api/bots/b1/active-branch", Open),
            ("POST", "/api/bots/b1/compact", Gap("D2")),
            ("POST", "/api/bots/b1/context", Gap("D2")),
            ("POST", "/api/bots/b1/start-fresh", Gap("B1")),
            ("POST", "/api/bots/b1/projects", Gap("B1")),
            ("PATCH", "/api/bots/b1/projects/p1", Gap("B1")),
            ("DELETE", "/api/bots/b1/projects/p1", Gap("B1")),
            ("POST", "/api/bots/b1/setup-request", Gap("B3")),
            ("DELETE", "/api/bots/b1/setup-request", Gap("B3")),
            ("POST", "/api/bots/b1/tasks", Open),
            ("POST", "/api/bots/b1/tasks/t1", Gap("B1")),
            ("PATCH", "/api/bots/b1/tasks/t1", Open),
            ("DELETE", "/api/bots/b1/tasks/t1", Gap("B1")),
            ("POST", "/api/bots/b1/tasks/t1/forks", Open),
            ("POST", "/api/bots/b1/tasks/t1/title", Open),
            ("POST", "/api/side-question", Gap("B4")),
            ("DELETE", "/api/side-question/q1", Gap("B4")),
            ("GET", "/api/bots/b1/overview", Gap("B3")),
            ("GET", "/api/bots/b1/memory/capacity", Open),
            ("GET", "/api/bots/b1/memory/upkeep", Open),
            ("GET", "/api/bots/b1/memory", Open),
            ("GET", "/api/bots/b1/memory/file", Open),
            ("PUT", "/api/bots/b1/memory/file", Open),
            ("GET", "/api/bots/b1/memory/journal", Open),
            ("POST", "/api/bots/b1/memory/journal/j1/revert", Open),
            ("GET", "/api/bots/b1/command-allowlist", Open),
            ("POST", "/api/bots/b1/command-allowlist", Open),
            ("DELETE", "/api/bots/b1/command-allowlist/c1", Open),
            ("GET", "/api/bots/b1/activity", Gap("B3")),
            ("GET", "/api/bots/b1/mcp-servers", Gap("D3")),
            ("GET", "/api/mcp/servers", Gap("D3")),
            ("POST", "/api/mcp/servers", Gap("D3")),
            ("PATCH", "/api/mcp/servers/github", Gap("D3")),
            ("POST", "/api/mcp/servers/github/sign-in", Gap("D3")),
            (
                "GET",
                "/api/mcp/servers/github/sign-in/0123abcd-0123-4567-89ab-0123456789ab",
                Gap("D3"),
            ),
            (
                "POST",
                "/api/mcp/servers/github/sign-in/0123abcd-0123-4567-89ab-0123456789ab",
                Gap("D3"),
            ),
            ("GET", "/api/bots/b1/skills", Open),
            ("POST", "/api/bots/b1/skills", Open),
            ("PATCH", "/api/bots/b1/skills/s1", Open),
            ("DELETE", "/api/bots/b1/skills/s1", Open),
            ("POST", "/api/bots/b1/skill-template", Open),
            ("GET", "/api/bots/b1/history", Gap("B3")),
            ("POST", "/api/bots/b1/history/rollback", Gap("B3")),
            ("GET", "/api/bots/b1/slack-management", Open),
            ("GET", "/api/connectors/composio-users", Open),
            ("POST", "/api/connectors/composio-users", Open),
            ("POST", "/api/connectors/composio-users/refresh", Open),
            ("GET", "/api/connectors/composio-users/organizations", Open),
            ("POST", "/api/connectors/composio-users/organizations", Open),
            ("GET", "/api/computers/vps", Gap("B3")),
            ("GET", "/api/images/openrouter-models", Gap("E8")),
            ("POST", "/api/images/test", Gap("E8")),
            ("GET", "/api/videos/models", Gap("E8")),
            ("POST", "/api/videos/test", Gap("E8")),
            ("GET", "/api/team-library/catalog", Gap("E5")),
            ("GET", "/api/team-library/teams/acme-1", Gap("E5")),
            ("GET", "/api/share/library", Gap("E5")),
            ("POST", "/api/share/import", Gap("E5")),
            ("POST", "/api/teams/import", Gap("E5")),
            ("GET", "/api/org-library", Gap("E5")),
            ("POST", "/api/org-library/add", Gap("E5")),
            ("GET", "/api/bots/b1/system-prompt", Gap("B3")),
            ("GET", "/api/bots/b1/bot-api", Open),
            ("POST", "/api/bots/b1/bot-api", Open),
            ("POST", "/api/bots/b1/bot-api/new-key", Open),
            ("PUT", "/api/bots/b1/skills-library", Open),
            ("GET", "/api/skill-burgers", Open),
            ("GET", "/api/skill-burgers/daily-brief", Open),
            ("DELETE", "/api/skill-burgers/daily-brief", Open),
            ("GET", "/api/bots/b1/quick-actions", Gap("B3")),
            ("GET", "/api/bots/b1/data", Gap("E9")),
            ("POST", "/api/bots/b1/data/page", Gap("E9")),
            ("GET", "/api/bots/b1/data/cards/c_12/image", Gap("E9")),
            ("GET", "/api/team-memory", Gap("E4")),
            ("POST", "/api/team-memory", Gap("E4")),
            ("PATCH", "/api/team-memory/m1", Gap("E4")),
            ("DELETE", "/api/team-memory/m1", Gap("E4")),
            ("GET", "/api/vault", Open),
            ("POST", "/api/vault/secrets", Open),
            (
                "PATCH",
                "/api/vault/secrets/0123abcd-0123-4567-89ab-0123456789ab",
                Open,
            ),
            (
                "DELETE",
                "/api/vault/secrets/0123abcd-0123-4567-89ab-0123456789ab",
                Open,
            ),
            ("POST", "/api/logins", Open),
            (
                "PATCH",
                "/api/logins/0123abcd-0123-4567-89ab-0123456789ab",
                Open,
            ),
            (
                "DELETE",
                "/api/logins/0123abcd-0123-4567-89ab-0123456789ab",
                Open,
            ),
            ("GET", "/api/profile/learned", Open),
            ("POST", "/api/profile/learned/l1/remove", Open),
            ("GET", "/api/browser-sites", Gap("E6")),
            ("POST", "/api/browser-sites/sign-out", Gap("E6")),
            ("PATCH", "/api/bots/b1/profile", Gap("B3")),
            ("PATCH", "/api/bots/b1/model", Gap("B1")),
            ("POST", "/api/bots/b1/avatar/generate", Gap("E8")),
            ("POST", "/api/bots/b1/computer/join", Gap("E6")),
            ("POST", "/api/bots/b1/computer/control", Gap("E6")),
            ("POST", "/api/bots/b1/computer/screenshot", Gap("E6")),
            ("POST", "/api/bots/b1/computer/viewer-close", Gap("E6")),
            ("GET", "/api/bots/b1/browser/live", Gap("E6")),
            ("POST", "/api/bots/b1/browser/action", Gap("E6")),
            ("POST", "/api/bots/b1/local-computer/screenshot", Gap("E6")),
            ("POST", "/api/bots/b1/local-computer/join", Gap("E6")),
            ("POST", "/api/groups", Open),
            ("PATCH", "/api/groups/g1", Open),
            ("PATCH", "/api/groups/g1/setup", Open),
            ("POST", "/api/groups/g1/holds", Open),
            ("POST", "/api/groups/g1/messages", Open),
            ("POST", "/api/groups/g1/interrupt", Open),
            ("DELETE", "/api/groups/g1/queue/q1", Open),
            ("POST", "/api/groups/g1/queue/q1/steer", Open),
            ("POST", "/api/groups/g1/read", Open),
            ("POST", "/api/groups/g1/tasks", Open),
            ("POST", "/api/groups/g1/tasks/t1", Open),
            ("PATCH", "/api/groups/g1/tasks/t1", Open),
            ("DELETE", "/api/groups/g1/tasks/t1", Gap("E3")),
            ("GET", "/api/groups/g1/threads/summary", Open),
            ("GET", "/api/threads/t1/messages", Open),
            ("GET", "/api/threads/t1/goals", Open),
            ("GET", "/api/threads/t1/messages/m1/image", Open),
            ("GET", "/api/threads/t1/messages/m1/tool", Open),
            ("GET", "/api/threads/t1/messages/m1/app", Gap("E6")),
            ("GET", "/api/threads/t1/messages/m1/app/download", Gap("E6")),
            ("POST", "/api/bots/b1/apps/a1/rpc", Gap("E6")),
            ("POST", "/api/bots/b1/apps/a1/context", Gap("E6")),
            ("GET", "/api/local-apps", Gap("E6")),
            ("GET", "/api/local-apps/la_0123456789abcdef/app", Gap("E6")),
            ("GET", "/api/published-apps", Open),
            ("GET", "/api/home-widgets", Open),
            ("DELETE", "/api/home-widgets/hwAbc123", Open),
            ("DELETE", "/api/home-widgets/hwAbc12", Refused(404)),
            ("DELETE", "/api/home-widgets/hwAbc123/x", Refused(404)),
            ("POST", "/api/home-widgets", Refused(404)),
            ("POST", "/api/threads/t1/messages/m1/file", Open),
            ("POST", "/api/threads/t1/messages/m1/reactions", Open),
            ("GET", "/api/threads/t1/export", Open),
            ("POST", "/api/threads/t1/respond", Open),
            ("GET", "/api/search", Open),
            ("POST", "/api/attachments", Open),
            ("GET", "/api/attachments/3f2c9a1e-photo.jpg", Open),
            ("GET", "/api/attachments/voice-1.wav", Open),
            ("GET", "/api/attachments/Photo_1.PNG", Open),
            ("DELETE", "/api/attachments/3f2c9a1e-note.txt", Open),
            ("DELETE", "/api/attachments/note_1.txt", Open),
            ("POST", "/api/files", Open),
            ("GET", "/api/attachment-storage", Open),
            ("POST", "/api/attachment-storage", Open),
            ("GET", "/api/tts/voices", Open),
            ("POST", "/api/tts/prepare", Open),
            ("POST", "/api/tts/speak", Open),
            ("GET", "/api/tts/voice-memo", Gap("E8")),
            ("POST", "/api/tts/voice-memo", Gap("E8")),
            ("POST", "/api/live/session", Open),
            ("POST", "/api/live/call/end", Open),
            ("GET", "/api/live/call", Open),
            ("PATCH", "/api/live/settings", Gap("E8")),
            ("POST", "/api/live/relay", Gap("E8")),
            ("PUT", "/api/phones/self", Open),
            ("GET", "/api/phones/self", Open),
            ("DELETE", "/api/phones/self", Open),
            ("GET", "/api/phones/self/jobs", Open),
            ("POST", "/api/phones/self/jobs/job-1/lease", Open),
            ("POST", "/api/phones/self/jobs/job_1/result", Open),
            ("PUT", "/api/push/device", Open),
            ("GET", "/api/push/device", Open),
            ("DELETE", "/api/push/device", Open),
            ("PUT", "/api/push/presence", Open),
            ("PUT", "/api/push/activity", Open),
            ("GET", "/api/push/activity", Open),
            ("DELETE", "/api/push/activity", Open),
            ("GET", "/api/inbox", Open),
            ("GET", "/api/inbox/count", Open),
            ("POST", "/api/inbox/read-all", Open),
            ("POST", "/api/inbox/n1/read", Open),
            ("POST", "/api/inbox/n1/unread", Open),
            ("POST", "/api/inbox/n1/done", Open),
            ("GET", "/api/notifications", Open),
            ("POST", "/api/notifications/read-all", Open),
            ("POST", "/api/notifications/n1/read", Open),
            ("GET", "/api/announcements", Open),
            ("POST", "/api/presence/active", Open),
            ("GET", "/api/routines", Open),
            ("POST", "/api/routines", Open),
            ("PATCH", "/api/routines/r1", Open),
            ("DELETE", "/api/routines/r1", Open),
            ("POST", "/api/routines/r1/run", Gap("E2")),
            ("POST", "/api/routine-runs/r1/seen", Open),
            ("POST", "/api/limit-resets/continue", Open),
            ("GET", "/api/limit-resets", Open),
            ("GET", "/api/calendar-calls", Open),
            ("POST", "/api/calendar-calls", Open),
            ("PATCH", "/api/calendar-calls/c1", Open),
            ("DELETE", "/api/calendar-calls/c1", Open),
            ("GET", "/api/webhooks", Open),
            ("POST", "/api/webhooks", Open),
            ("PATCH", "/api/webhooks/w1", Open),
            ("DELETE", "/api/webhooks/w1", Open),
            ("POST", "/api/webhooks/w1/rotate", Open),
            ("GET", "/api/app-triggers", Open),
            ("POST", "/api/app-triggers", Open),
            ("GET", "/api/app-triggers/events", Open),
            ("PATCH", "/api/app-triggers/a1", Open),
            ("DELETE", "/api/app-triggers/a1", Open),
            ("POST", "/api/app-triggers/a1/test", Open),
            ("GET", "/api/usage", Open),
            ("GET", "/api/usage/insights", Open),
            ("PUT", "/api/usage/caps", Open),
            ("GET", "/api/github/sign-in", Open),
            ("POST", "/api/github/sign-in/token", Open),
            ("GET", "/api/connectors/catalog", Open),
            ("GET", "/api/connectors/connected", Open),
            ("GET", "/api/connectors", Open),
            ("POST", "/api/connectors/gmail/authorize", Open),
            ("DELETE", "/api/connectors/gmail/accounts/a1", Open),
            ("GET", "/api/bots/b1/connector-cards/c1/status", Open),
            ("POST", "/api/bots/b1/connector-cards/c1/resume", Open),
            ("POST", "/api/bots/b1/secret-cards/s1/dismiss", Open),
            ("POST", "/api/bots/b1/sign-in-cards/s1/done", Open),
            ("PATCH", "/api/config", Refused(403)),
            ("DELETE", "/api/config", Refused(403)),
            ("POST", "/api/config", Refused(403)),
            ("GET", "/api/config/", Refused(404)),
            ("GET", "/api/companion", Refused(403)),
            ("GET", "/api/companion/devices", Refused(403)),
            ("DELETE", "/api/devices/d1", Refused(403)),
            ("GET", "/api/companionx", Refused(404)),
            ("POST", "/api/live/device-revoked", Refused(404)),
            ("POST", "/api/local-computer/start", Refused(403)),
            ("GET", "/api/webhooks/w1/address", Refused(403)),
            ("DELETE", "/api/connectors/gmail", Refused(403)),
            ("POST", "/api/routines/r1/pause", Refused(403)),
            ("POST", "/api/teams/export", Refused(403)),
            ("GET", "/api/bots/", Refused(404)),
            ("HEAD", "/api/bots", Refused(404)),
            ("OPTIONS", "/api/bots", Refused(404)),
            ("POST", "/api/bots/b1/messages/", Refused(404)),
            ("POST", "/api/bots/b%2F1/messages", Refused(404)),
            ("POST", "/api/bots/../messages", Refused(404)),
            ("POST", "/api/bots/b.1/messages", Refused(404)),
            ("POST", "/api/bots//messages", Refused(404)),
            ("GET", "/api/bots/b1/messages", Refused(404)),
            ("PUT", "/api/bots/b1/messages", Refused(404)),
            ("GET", "/api/threads/t1/messages/m1/image/", Refused(404)),
            ("GET", "/api/threads/t1%2F..%2Fx/messages", Refused(404)),
            ("GET", "/api/threads/t1/messages/m1/raw", Refused(404)),
            ("POST", "/api/threads/t1/messages/m1/file/x", Refused(404)),
            ("GET", "/api/threads/t1/messages/m1/file", Refused(404)),
            ("POST", "/api/groups/g1/tasks/t1/x", Refused(404)),
            ("POST", "/api/groups/g1/tasks/t1/tasks/t2", Refused(404)),
            ("PATCH", "/api/bots/b1/tasks/t1/x", Refused(404)),
            ("POST", "/api/inbox/n.1/read", Refused(404)),
            ("POST", "/api/inbox/n1/archive", Refused(404)),
            ("GET", "/api/inbox/", Refused(404)),
            ("POST", "/api/inbox/n1/read/x", Refused(404)),
            ("GET", "/api/limit-resets/", Refused(404)),
            ("POST", "/api/limit-resets/release", Refused(404)),
            ("PUT", "/api/phones/self/", Refused(404)),
            ("POST", "/api/phones/self", Refused(404)),
            ("PATCH", "/api/phones/self", Refused(404)),
            ("POST", "/api/phones/self/jobs", Refused(404)),
            ("POST", "/api/phones/self/jobs/job-1/cancel", Refused(404)),
            ("POST", "/api/phones/self/jobs/job%2F1/lease", Refused(404)),
            ("POST", "/api/phones/self/jobs/../lease", Refused(404)),
            ("POST", "/api/phones/self/jobs/a/b/lease", Refused(404)),
            ("POST", "/api/phones/self/jobs//lease", Refused(404)),
            ("GET", "/api/phones/self/jobs/job-1/lease", Refused(404)),
            ("GET", "/api/phones/self/jobs/", Refused(404)),
            ("POST", "/api/push/device", Refused(404)),
            ("PATCH", "/api/push/device", Refused(404)),
            ("GET", "/api/push/presence", Refused(404)),
            ("DELETE", "/api/push/presence", Refused(404)),
            ("POST", "/api/push/activity", Refused(404)),
            ("GET", "/api/push/other", Refused(404)),
            ("GET", "/api/attachments/..%2Fconfig.json", Refused(404)),
            ("GET", "/api/attachments/../config.json", Refused(404)),
            ("GET", "/api/attachments/sub/a.png", Refused(404)),
            ("GET", "/api/attachments/a.exe", Refused(404)),
            ("GET", "/api/attachments/a.png.exe", Refused(404)),
            ("DELETE", "/api/attachments/a.", Refused(404)),
            ("DELETE", "/api/attachments/a.abcdefghijk", Refused(404)),
            ("DELETE", "/api/attachments/.hidden", Refused(404)),
            ("POST", "/api/attachments/stale", Refused(404)),
            ("PATCH", "/api/instances/..", Refused(404)),
            ("DELETE", "/api/instances/...", Refused(404)),
            ("POST", "/api/instances/../install", Refused(404)),
            ("POST", "/api/instances/./claude-update", Refused(404)),
            ("GET", "/api/instances/../auth/status", Refused(404)),
            ("PATCH", "/api/instances/../claude-endpoint", Refused(404)),
            ("POST", "/api/instances/%2e%2e/install", Refused(404)),
            ("GET", "/api/instances/other", Refused(404)),
            ("POST", "/api/live/settings", Refused(404)),
            ("GET", "/api/live/call/", Refused(404)),
            ("POST", "/api/pair/x", Refused(404)),
            ("POST", "/api/routine-runs/r1/cancel", Open),
            ("POST", "/api/webhooks/w1/test", Gap("E2")),
            ("POST", "/api/notifications/clear", Refused(404)),
            ("POST", "/api/notifications/n.1/read", Refused(404)),
            ("GET", "/api/notifications/", Refused(404)),
            ("DELETE", "/api/announcements", Refused(404)),
            ("POST", "/api/announcements", Refused(404)),
            ("GET", "/api/routines/r1", Refused(403)),
            ("PATCH", "/api/routines", Refused(403)),
            ("PATCH", "/api/routines/r.1", Refused(403)),
            ("DELETE", "/api/routines/r1/x", Refused(403)),
            ("POST", "/api/routines/wake", Refused(403)),
            ("POST", "/api/routine-runs/seen-all", Refused(404)),
            ("POST", "/api/routine-runs/r1/retry", Refused(404)),
            ("POST", "/api/routine-runs/r.1/seen", Refused(404)),
            ("GET", "/api/routine-runs/r1/seen", Refused(404)),
            ("GET", "/api/calendar-calls/c1", Refused(404)),
            ("POST", "/api/calendar-calls/c1/room", Refused(404)),
            ("PATCH", "/api/calendar-calls", Refused(404)),
            ("GET", "/api/webhooks/w1", Refused(403)),
            ("POST", "/api/webhooks/w1/pause", Refused(403)),
            ("PATCH", "/api/webhooks/w.1", Refused(403)),
            ("POST", "/api/app-triggers/sync", Refused(404)),
            ("GET", "/api/usage.csv", Refused(404)),
            ("GET", "/api/usage/caps", Refused(404)),
            ("GET", "/api/usage/traces", Refused(404)),
            ("PATCH", "/api/usage/caps", Refused(404)),
            ("POST", "/api/groups/g1/tasks/t1/forks", Refused(404)),
            ("POST", "/api/bots/b1/tasks/t1/forks/x", Refused(404)),
            ("POST", "/api/bots/b1/tasks/t.1/forks", Refused(404)),
            ("GET", "/api/bots/b1/tasks/t1/title", Refused(404)),
            ("POST", "/api/bots/b1/tasks//title", Refused(404)),
            (
                "POST",
                "/api/threads/t1/messages/m1/reactions/x",
                Refused(404),
            ),
            (
                "DELETE",
                "/api/threads/t1/messages/m1/reactions",
                Refused(404),
            ),
            ("POST", "/api/threads/t1/export", Refused(404)),
            ("GET", "/api/threads/t1/export/x", Refused(404)),
            ("GET", "/api/attachments/Photo_1.Png", Open),
            ("GET", "/api/attachments/a_b.PNG.exe", Refused(404)),
            ("GET", "/api/attachments/_.MP3", Open),
            ("DELETE", "/api/attachments/note_1.TXT", Open),
            ("DELETE", "/api/attachments/note.1.txt", Refused(404)),
            ("PUT", "/api/attachment-storage", Refused(404)),
            ("GET", "/api/attachment-storage/", Refused(404)),
            ("POST", "/api/bots/b1/secret-cards/s1/resume", Open),
            ("GET", "/api/logins", Refused(404)),
            ("GET", "/api/vault/secrets", Refused(404)),
            ("GET", "/api/vault/1password", Refused(404)),
            ("POST", "/api/vault/1password/connect", Refused(404)),
            ("PUT", "/api/vault/1password/items", Refused(404)),
            ("POST", "/api/vault/bitwarden/connect", Refused(404)),
            ("PATCH", "/api/vault/secrets/s1", Refused(404)),
            (
                "PATCH",
                "/api/vault/secrets/0123ABCD-0123-4567-89ab-0123456789ab",
                Refused(404),
            ),
            (
                "DELETE",
                "/api/logins/0123abcd-0123-4567-89ab-0123456789ab/x",
                Refused(404),
            ),
            (
                "GET",
                "/api/logins/0123abcd-0123-4567-89ab-0123456789ab",
                Refused(404),
            ),
            ("PUT", "/api/bots/b1/command-allowlist", Refused(404)),
            ("DELETE", "/api/bots/b1/command-allowlist", Refused(404)),
            ("POST", "/api/bots/b1/command-allowlist/c1", Refused(404)),
            ("GET", "/api/bots/b.1/command-allowlist", Refused(404)),
            ("GET", "/api/bots/b1/secret-cards/s1/provide", Refused(404)),
            ("POST", "/api/bots/b1/secret-cards/s1/value", Refused(404)),
            ("POST", "/api/bots/b1/secret-cards/s.1/save", Refused(404)),
            ("POST", "/api/bots/b1/secret-cards/s1/save/x", Refused(404)),
        ];

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let mut devices = DeviceStore::open(directory.path(), now).unwrap();
        let code = devices.open_pairing(now).unwrap().token().to_owned();
        let paired = devices
            .redeem_encrypted_pairing(&code, "Phone", None, None, now)
            .unwrap()
            .receipt;
        let (_, control) = router(
            HostKey::from_private(&[1; 32]).unwrap(),
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let peer = control
            .0
            .store
            .lock()
            .unwrap()
            .device_peer(paired.device.id.clone());
        let (identity, _) = watch::channel(peer);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", paired.token()).parse().unwrap(),
        );
        for (method, target, node) in ROUTES {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            let uri: axum::http::Uri = target.parse().unwrap();
            let verdict = authorize(&control.0, &identity, &method, &uri, &headers);
            match node {
                Open => assert!(
                    verdict.is_ok(),
                    "{method} {target} must reach the backend as pinned Companion lets it"
                ),
                Gap(owner) => assert!(
                    verdict.is_err(),
                    "{method} {target} is a recorded gap ({owner}): move it to Open with its route"
                ),
                Refused(status) => assert!(
                    matches!(&verdict, Err((refused, _)) if refused.as_u16() == *status),
                    "{method} {target} must be refused with {status} as pinned Companion refuses it"
                ),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_stalled_without_yamux_credit_resets_its_pipe() {
        use super::super::{Endpoints, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let mut devices = DeviceStore::open(directory.path(), now).unwrap();
        let code = devices.open_pairing(now).unwrap().token().to_owned();
        let device = devices
            .redeem_encrypted_pairing(&code, "Phone", None, None, now)
            .unwrap()
            .receipt;
        let (_, control) = router(
            HostKey::from_private(&[1; 32]).unwrap(),
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let peer = control
            .0
            .store
            .lock()
            .unwrap()
            .device_peer(device.device.id.clone());
        let (identity, _) = watch::channel(peer);
        let app = Router::new().route(
            "/api/bots",
            axum::routing::get(|| async { Body::from(vec![b'x'; PIPE_BYTES * 4]) }),
        );
        let mut pipe = Pipe::new(app, control.0.clone(), identity);
        let request = format!(
            "GET /api/bots HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\r\n",
            device.token()
        );
        assert!(pipe.enqueue(request.as_bytes(), SESSION_PENDING_BYTES));
        let mut output = [0; PIPE_BYTES];
        assert!(matches!(
            poll_fn(|cx| pipe.poll(&mut output, cx)).await,
            Io::Wrote(_)
        ));
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(6),
                poll_fn(|cx| pipe.poll(&mut output, cx))
            )
            .await
            .expect("the blocked HTTP writer must release the pipe without more credit"),
            Io::Fault
        ));
    }

    #[test]
    fn attachment_paths_match_the_pinned_companion_allowlist() {
        assert!(attachment_download("/api/attachments/3f2c9a1e-photo.jpg"));
        assert!(attachment_download("/api/attachments/voice-note-1.mp3"));
        assert!(attachment_download("/api/attachments/voice-note-1.wav"));
        assert!(attachment_download("/api/attachments/avatar-123.webp"));
        for path in [
            "/api/attachments/../config.json",
            "/api/attachments/..%2Fconfig.json",
            "/api/attachments/sub/photo.jpg",
            "/api/attachments/photo",
            "/api/attachments/.hidden",
            "/api/attachments/photo.jpg.",
        ] {
            assert!(!attachment_download(path), "refuse {path}");
            assert!(!attachment_delete(path), "refuse {path}");
        }
        assert!(attachment_delete("/api/attachments/3f2c9a1e-photo.jpg"));
        assert!(attachment_delete("/api/attachments/photo.jpeg"));
    }

    #[tokio::test]
    async fn upload_forward_streams_before_eof_and_refuses_revocation() {
        use super::super::{Endpoints, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};
        use futures_util::StreamExt;

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let mut devices = DeviceStore::open(directory.path(), now).unwrap();
        let code = devices.open_pairing(now).unwrap().token().to_owned();
        let device = devices
            .redeem_encrypted_pairing(&code, "Phone", None, None, now)
            .unwrap()
            .receipt;
        let (_, control) = router(
            HostKey::from_private(&[1; 32]).unwrap(),
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let peer = control
            .0
            .store
            .lock()
            .unwrap()
            .device_peer(device.device.id.clone());
        let (identity, _) = watch::channel(peer);
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let seen_tx = Arc::new(std::sync::Mutex::new(Some(seen_tx)));
        let app = Router::new().route(
            "/api/files",
            axum::routing::post(move |request: Request<Body>| {
                let seen_tx = seen_tx.clone();
                async move {
                    assert!(request.extensions().get::<CompanionDevice>().is_some());
                    let grant = request
                        .extensions()
                        .get::<CompanionUploadGrant>()
                        .unwrap()
                        .clone();
                    let mut body = request.into_body().into_data_stream();
                    assert_eq!(body.next().await.unwrap().unwrap().as_ref(), b"first");
                    seen_tx.lock().unwrap().take().unwrap().send(()).unwrap();
                    assert!(body.next().await.unwrap().is_err());
                    assert!(!grant.is_authorized());
                    StatusCode::BAD_REQUEST
                }
            }),
        );
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(
            futures_util::stream::once(async {
                Ok::<_, std::io::Error>(hyper::body::Bytes::from_static(b"first"))
            })
            .chain(futures_util::stream::once(async move {
                release_rx.await.unwrap();
                Ok::<_, std::io::Error>(hyper::body::Bytes::from_static(b"second"))
            })),
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/files?name=note.txt")
            .header(header::AUTHORIZATION, format!("Bearer {}", device.token()))
            .header(header::CONTENT_TYPE, "text/plain")
            .body(body)
            .unwrap();
        let pending = tokio::spawn(forward_upload(app, control.0.clone(), identity, request));
        tokio::time::timeout(Duration::from_secs(2), seen_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(control.revoke(&device.device.id).unwrap());
        release_tx.send(()).unwrap();
        let denial = tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(denial.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test(start_paused = true)]
    async fn upload_routes_reach_the_fixture_as_uploads() {
        use super::super::{Endpoints, now_ms, router};
        use crate::{companion::HostKey, devices::DeviceStore};

        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let mut devices = DeviceStore::open(directory.path(), now).unwrap();
        let code = devices.open_pairing(now).unwrap().token().to_owned();
        let device = devices
            .redeem_encrypted_pairing(&code, "Phone", None, None, now)
            .unwrap()
            .receipt;
        let (_, control) = router(
            HostKey::from_private(&[1; 32]).unwrap(),
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );
        let peer = control
            .0
            .store
            .lock()
            .unwrap()
            .device_peer(device.device.id.clone());
        let (identity, _) = watch::channel(peer);
        let authorize = |method: &Method, target: &str| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                header::AUTHORIZATION,
                format!("Bearer {}", device.token()).parse().unwrap(),
            );
            let uri: axum::http::Uri = target.parse().unwrap();
            authorize(&control.0, &identity, method, &uri, &headers)
        };
        assert!(matches!(
            authorize(&Method::POST, "/api/attachments"),
            Ok((Route::Upload, _))
        ));
        assert!(matches!(
            authorize(&Method::POST, "/api/files?name=note.txt"),
            Ok((Route::Upload, _))
        ));
        assert!(matches!(
            authorize(&Method::GET, "/api/attachments/3f2c9a1e-photo.jpg"),
            Ok((Route::Read, _))
        ));
        assert!(matches!(
            authorize(&Method::DELETE, "/api/attachments/3f2c9a1e-photo.jpg"),
            Ok((Route::Upload, _))
        ));
        assert!(matches!(
            authorize(&Method::DELETE, "/api/attachments/../config.json"),
            Err((StatusCode::NOT_FOUND, _))
        ));
        assert!(matches!(
            authorize(&Method::POST, "/api/attachments/stale"),
            Err((StatusCode::NOT_FOUND, _))
        ));
    }

    #[tokio::test]
    async fn an_early_http_refusal_is_drained_after_the_origin_stops_reading() {
        let (socket, mut origin) = duplex(PIPE_BYTES);
        let mut pipe = Pipe {
            socket,
            handler: None,
            input: b"unread request body".to_vec(),
            offset: 0,
            input_ended: false,
            input_closed: false,
            output_closed: false,
            read_limit: PIPE_BYTES,
        };
        let refusal = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
        origin.write_all(refusal).await.unwrap();
        drop(origin);

        let mut output = [0; PIPE_BYTES];
        assert!(matches!(
            poll_fn(|cx| pipe.poll(&mut output, cx)).await,
            Io::InputClosed
        ));
        assert!(matches!(
            poll_fn(|cx| pipe.poll(&mut output, cx)).await,
            Io::Read(length) if &output[..length] == refusal
        ));
        assert!(matches!(
            poll_fn(|cx| pipe.poll(&mut output, cx)).await,
            Io::OutputClosed
        ));
    }
}
