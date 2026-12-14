#[cfg(feature = "contract-fixture")]
mod endpoints;
#[cfg(feature = "contract-fixture")]
pub use endpoints::Endpoints;
#[cfg(feature = "contract-fixture")]
pub mod origin;

use super::{
    HostKey, MAX_RECORD_BYTES, NONCE_LIMIT, Session,
    yamux::{GoAway, Incoming, Mux, StreamId},
};
use crate::devices::DeviceStore;
use axum::{
    Router,
    body::Bytes,
    extract::ws::{
        CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
    },
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::IntoResponse,
    routing::any,
};
use std::{
    collections::BTreeMap,
    future::Future,
    io,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, SemaphorePermit, watch},
    time::{Instant, sleep_until, timeout},
};

const SUBPROTOCOL: &str = "omb-e2e.v1";
const REJECTED: u16 = 4001;
const DEADLINE: u16 = 4002;
const PROTOCOL: u16 = 4000;
const NORMAL: u16 = 1000;
const GOING_AWAY: u16 = 1001;
const PAIRING_TIMEOUT: Duration = Duration::from_secs(150);
#[cfg(feature = "contract-fixture")]
const UNCONFIRMED_DEVICE_TIMEOUT: Duration = Duration::from_secs(300);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const PONG_TIMEOUT: Duration = Duration::from_secs(10);

struct State {
    key: HostKey,
    #[cfg(feature = "contract-fixture")]
    endpoints: Endpoints,
    store: Mutex<Registry>,
    pending: Semaphore,
    #[cfg(feature = "contract-fixture")]
    large_chat_bodies: Semaphore,
}

struct Registry {
    devices: DeviceStore,
    sessions: BTreeMap<String, watch::Sender<()>>,
    #[cfg(feature = "contract-fixture")]
    invitation_expiry: Option<tokio::task::AbortHandle>,
    #[cfg(feature = "contract-fixture")]
    unconfirmed: BTreeMap<String, tokio::task::AbortHandle>,
}

#[derive(Clone)]
enum Peer {
    Pairing {
        deadline: Instant,
    },
    Device {
        #[cfg(feature = "contract-fixture")]
        id: Arc<str>,
        revoked: watch::Receiver<()>,
    },
}

impl Registry {
    fn device_peer(&mut self, id: String) -> Peer {
        let revoked = self
            .sessions
            .entry(id.clone())
            .or_insert_with(|| watch::channel(()).0)
            .subscribe();
        Peer::Device {
            #[cfg(feature = "contract-fixture")]
            id: Arc::from(id),
            revoked,
        }
    }

    #[cfg(feature = "contract-fixture")]
    fn confirm_device(&mut self, id: &str) {
        if let Some(timer) = self.unconfirmed.remove(id) {
            timer.abort();
        }
    }

    fn detach_device(&mut self, id: &str) {
        self.sessions.remove(id);
        #[cfg(feature = "contract-fixture")]
        self.confirm_device(id);
    }

    fn revoke(&mut self, id: &str) -> io::Result<bool> {
        if !self.devices.revoke(id)? {
            return Ok(false);
        }
        self.detach_device(id);
        Ok(true)
    }
}

#[cfg(feature = "contract-fixture")]
impl Drop for Registry {
    fn drop(&mut self) {
        if let Some(timer) = &self.invitation_expiry {
            timer.abort();
        }
        for timer in self.unconfirmed.values() {
            timer.abort();
        }
    }
}

#[cfg(feature = "contract-fixture")]
impl State {
    fn track_unconfirmed(self: &Arc<Self>, store: &mut Registry, id: &str) {
        let id = id.to_owned();
        let pending_id = id.clone();
        let state = Arc::downgrade(self);
        let deadline = Instant::now() + UNCONFIRMED_DEVICE_TIMEOUT;
        let timer = tokio::spawn(async move {
            sleep_until(deadline).await;
            if let Some(state) = state.upgrade()
                && let Ok(mut store) = state.store.lock()
                && store.unconfirmed.remove(&pending_id).is_some()
            {
                let _ = store.revoke(&pending_id);
            }
        });
        store.unconfirmed.insert(id, timer.abort_handle());
    }
}

#[derive(Clone)]
pub struct Control(Arc<State>);

impl Control {
    #[cfg(feature = "contract-fixture")]
    pub fn open_pairing(&self) -> io::Result<serde_json::Value> {
        let now = now_ms()?;
        let mut store = self
            .0
            .store
            .lock()
            .map_err(|_| io::Error::other("device registry unavailable"))?;
        let window = store.devices.open_pairing(now)?;
        let expires_at = window.expires_at;
        let invitation = self.0.invitation(window);
        let state = Arc::downgrade(&self.0);
        let deadline = Instant::now() + Duration::from_millis(expires_at - now);
        let timer = tokio::spawn(async move {
            sleep_until(deadline).await;
            if let Some(state) = state.upgrade()
                && let Ok(mut store) = state.store.lock()
            {
                store
                    .devices
                    .pairing(now_ms().unwrap_or(expires_at).max(expires_at));
            }
        });
        if let Some(previous) = store.invitation_expiry.replace(timer.abort_handle()) {
            previous.abort();
        }
        Ok(invitation)
    }

    pub fn revoke(&self, id: &str) -> io::Result<bool> {
        let mut store = self
            .0
            .store
            .lock()
            .map_err(|_| io::Error::other("device registry unavailable"))?;
        store.revoke(id)
    }
}

pub fn router<F>(
    key: HostKey,
    store: DeviceStore,
    #[cfg(feature = "contract-fixture")] endpoints: Endpoints,
    serve: impl Fn(DirectSession) -> F + Clone + Send + Sync + 'static,
) -> (Router, Control)
where
    F: Future<Output = ()> + Send + 'static,
{
    let state = Arc::new(State {
        key,
        #[cfg(feature = "contract-fixture")]
        endpoints,
        store: Mutex::new(Registry {
            devices: store,
            sessions: BTreeMap::new(),
            #[cfg(feature = "contract-fixture")]
            invitation_expiry: None,
            #[cfg(feature = "contract-fixture")]
            unconfirmed: BTreeMap::new(),
        }),
        pending: Semaphore::new(16),
        #[cfg(feature = "contract-fixture")]
        large_chat_bodies: Semaphore::new(2),
    });
    let control = Control(Arc::clone(&state));
    let router = Router::new().route(
        "/v1/e2e",
        any(
            move |method: Method,
                  headers: HeaderMap,
                  ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>| async move {
                if let Err(status) = validate_upgrade(&method, &headers) {
                    let mut response = status.into_response();
                    if status == StatusCode::UPGRADE_REQUIRED {
                        response.headers_mut().insert(
                            header::SEC_WEBSOCKET_VERSION,
                            "13".parse().expect("valid WebSocket version"),
                        );
                    }
                    return response;
                }
                let ws = match ws {
                    Ok(ws) => ws.protocols([SUBPROTOCOL]),
                    Err(_) => return StatusCode::BAD_REQUEST.into_response(),
                };
                if ws.selected_protocol().is_none() {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                ws.read_buffer_size(4096)
                    .write_buffer_size(0)
                    .max_write_buffer_size(2 * MAX_RECORD_BYTES)
                    .max_message_size(MAX_RECORD_BYTES)
                    .max_frame_size(MAX_RECORD_BYTES)
                    .on_upgrade(move |mut socket| async move {
                        let session = match state.pending.try_acquire() {
                            Ok(slot) => handshake(&mut socket, &state, slot).await,
                            Err(_) => Err(REJECTED),
                        };
                        match session {
                            Ok((noise, peer)) => {
                                let (identity, peer) = watch::channel(peer);
                                serve(DirectSession {
                                    socket,
                                    noise,
                                    peer,
                                    _identity: identity,
                                    #[cfg(feature = "contract-fixture")]
                                    state,
                                    mux: Mux::default(),
                                    output: Vec::new(),
                                    keepalive: Keepalive::new(Instant::now()),
                                    closed: false,
                                })
                                .await
                            }
                            Err(code) => close(&mut socket, code).await,
                        }
                    })
            },
        ),
    );
    (router, control)
}

fn single_header(headers: &HeaderMap, key: HeaderName) -> Option<&[u8]> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value.as_bytes())
}

fn validate_upgrade(method: &Method, headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }
    let upgrade = single_header(headers, header::UPGRADE);
    let wants_upgrade = headers.get_all(header::CONNECTION).iter().any(|value| {
        value
            .as_bytes()
            .split(|&byte| byte == b',')
            .any(|token| token.trim_ascii().eq_ignore_ascii_case(b"upgrade"))
    });
    if *method != Method::GET
        || !upgrade.is_some_and(|value| value.eq_ignore_ascii_case(b"websocket"))
        || !wants_upgrade
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if single_header(headers, header::SEC_WEBSOCKET_VERSION) != Some(b"13") {
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    let Some(key) = single_header(headers, header::SEC_WEBSOCKET_KEY) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if key.len() != 24
        || &key[22..] != b"=="
        || !key[..22]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn now_ms() -> io::Result<u64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    u64::try_from(now.as_millis()).map_err(io::Error::other)
}

async fn handshake(
    socket: &mut WebSocket,
    state: &State,
    _slot: SemaphorePermit<'_>,
) -> Result<(Session, Peer), u16> {
    let message = timeout(HANDSHAKE_TIMEOUT, read_binary(socket))
        .await
        .map_err(|_| DEADLINE)?
        .map_err(|_| REJECTED)?;
    let Some(message) = message else {
        return Err(REJECTED);
    };
    let (accepted, response) = {
        let mut store = state.store.lock().map_err(|_| REJECTED)?;
        let now = now_ms().map_err(|_| REJECTED)?;
        let accepted = state
            .key
            .accept_direct(&mut store.devices, now, &message)
            .ok_or(REJECTED)?;
        let id = accepted.device.map(str::to_owned);
        let (noise, response) = (accepted.session, accepted.message);
        let peer = if let Some(id) = id {
            if !store
                .devices
                .mark_encrypted(&id, now)
                .map_err(|_| REJECTED)?
            {
                return Err(REJECTED);
            }
            #[cfg(feature = "contract-fixture")]
            store.confirm_device(&id);
            store.device_peer(id)
        } else {
            Peer::Pairing {
                deadline: Instant::now() + PAIRING_TIMEOUT,
            }
        };
        ((noise, peer), response)
    };
    send(socket, Message::Binary(response.into())).await?;
    Ok(accepted)
}

async fn read_binary(socket: &mut WebSocket) -> Result<Option<Bytes>, u16> {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Binary(bytes))) => return Ok(Some(bytes)),
            Some(Ok(Message::Text(_))) => return Err(PROTOCOL),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Ok(None),
        }
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> Result<(), u16> {
    timeout(SEND_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| GOING_AWAY)?
        .map_err(|_| GOING_AWAY)
}

async fn close(socket: &mut WebSocket, code: u16) {
    let _ = send(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        })),
    )
    .await;
}

struct Keepalive {
    due: Instant,
    outstanding: Option<u32>,
    counter: u32,
}

impl Keepalive {
    fn new(now: Instant) -> Self {
        Self {
            due: now + PING_INTERVAL,
            outstanding: None,
            counter: 0,
        }
    }

    fn tick(&mut self, now: Instant) -> Result<u32, u16> {
        if self.outstanding.is_some() {
            return Err(GOING_AWAY);
        }
        self.counter = self.counter.wrapping_add(1);
        self.outstanding = Some(self.counter);
        self.due = now + PONG_TIMEOUT;
        Ok(self.counter)
    }

    fn pong(&mut self, value: u32) {
        if self.outstanding == Some(value) {
            self.outstanding = None;
            self.due += PING_INTERVAL - PONG_TIMEOUT;
        }
    }
}

pub enum Event {
    Opened(StreamId),
    Reset(StreamId),
    Stream {
        id: StreamId,
        data: Bytes,
        writable: bool,
        ended: bool,
    },
}

pub struct Input(Trigger);

enum Trigger {
    PeerChanged,
    PairingExpired,
    Keepalive,
    Record(Result<Option<Bytes>, u16>),
}

pub struct DirectSession {
    socket: WebSocket,
    noise: Session,
    peer: watch::Receiver<Peer>,
    _identity: watch::Sender<Peer>,
    #[cfg(feature = "contract-fixture")]
    state: Arc<State>,
    mux: Mux,
    output: Vec<u8>,
    keepalive: Keepalive,
    closed: bool,
}

impl DirectSession {
    pub async fn wait(&mut self) -> Input {
        if self.closed {
            return Input(Trigger::Record(Ok(None)));
        }
        let peer = self.peer.borrow_and_update().clone();
        let peer_event = async move {
            match peer {
                Peer::Pairing { deadline } => {
                    sleep_until(deadline).await;
                    Trigger::PairingExpired
                }
                Peer::Device { mut revoked, .. } => {
                    let _ = revoked.changed().await;
                    Trigger::PeerChanged
                }
            }
        };
        tokio::select! {
            biased;
            event = peer_event => Input(event),
            _ = self.peer.changed() => Input(Trigger::PeerChanged),
            _ = sleep_until(self.keepalive.due) => Input(Trigger::Keepalive),
            record = read_binary(&mut self.socket) => Input(Trigger::Record(record)),
        }
    }

    pub async fn handle(&mut self, input: Input) -> Option<Event> {
        if self.closed || self.removed().await {
            return None;
        }
        match self.process(input.0).await {
            Ok(event) => event,
            Err(code) => {
                self.close(code).await;
                None
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    async fn process(&mut self, input: Trigger) -> Result<Option<Event>, u16> {
        let record = match input {
            Trigger::PeerChanged => return Ok(None),
            Trigger::PairingExpired => {
                if matches!(*self.peer.borrow(), Peer::Pairing { .. }) {
                    return Err(NORMAL);
                }
                return Ok(None);
            }
            Trigger::Keepalive => {
                let value = self.keepalive.tick(Instant::now())?;
                self.send_frame(&Mux::ping(value)).await?;
                return Ok(None);
            }
            Trigger::Record(result) => result?,
        };
        let Some(record) = record else {
            self.closed = true;
            return Ok(None);
        };
        if self
            .noise
            .0
            .as_ref()
            .is_some_and(|state| state.receiving_nonce() >= NONCE_LIMIT)
        {
            return Err(NORMAL);
        }
        let plaintext = self.noise.open(&record).ok_or(PROTOCOL)?;
        let event = match self.mux.receive(&plaintext) {
            Ok(event) => event,
            Err(_) => {
                let go_away = self.mux.go_away(GoAway::Protocol);
                self.send_frame(&go_away).await?;
                return Err(PROTOCOL);
            }
        };
        match event {
            Incoming::Opened(id) => return Ok(Some(Event::Opened(id))),
            Incoming::Reset(id) => return Ok(Some(Event::Reset(id))),
            Incoming::Stream {
                id,
                data,
                writable,
                ended,
            } => {
                let length = data.len();
                let data = Bytes::from(plaintext);
                let data = data.slice(data.len() - length..);
                return Ok(Some(Event::Stream {
                    id,
                    data,
                    writable,
                    ended,
                }));
            }
            Incoming::Send(frame) => self.send_frame(&frame).await?,
            Incoming::Pong(value) => self.keepalive.pong(value),
            Incoming::GoAway(code) if code != 0 => return Err(PROTOCOL),
            Incoming::GoAway(_) | Incoming::Ignored => {}
        }
        Ok(None)
    }

    async fn send_frame(&mut self, frame: &[u8]) -> Result<(), u16> {
        let record = self.noise.seal(frame).ok_or(NORMAL)?;
        send(&mut self.socket, Message::Binary(record.into())).await
    }

    async fn control(&mut self, frame: Option<[u8; 12]>) -> bool {
        if self.closed || self.removed().await {
            return false;
        }
        if let Some(frame) = frame
            && let Err(code) = self.send_frame(&frame).await
        {
            self.close(code).await;
            return false;
        }
        true
    }

    pub async fn accept(&mut self, id: StreamId) -> bool {
        let frame = self.mux.accept(id);
        self.control(frame).await
    }

    pub async fn finish(&mut self, id: StreamId) -> bool {
        let frame = self.mux.finish(id);
        self.control(frame).await
    }

    pub async fn reset(&mut self, id: StreamId) -> bool {
        let frame = self.mux.reset(id);
        self.control(frame).await
    }

    pub async fn consumed(&mut self, id: StreamId, length: u32) -> bool {
        let frame = self.mux.consumed(id, length);
        self.control(frame).await
    }

    pub async fn write(&mut self, id: StreamId, data: &[u8]) -> usize {
        if self.closed || self.removed().await {
            return 0;
        }
        let length = self.mux.write(id, data, &mut self.output);
        if length == 0 {
            return 0;
        }
        let result = match self.noise.seal(&self.output) {
            Some(record) => send(&mut self.socket, Message::Binary(record.into())).await,
            None => Err(NORMAL),
        };
        if let Err(code) = result {
            self.close(code).await;
            return 0;
        }
        length
    }

    pub async fn shutdown(&mut self) {
        if !self.closed {
            let frame = self.mux.go_away(GoAway::Normal);
            self.control(Some(frame)).await;
            self.close(NORMAL).await;
        }
    }

    async fn removed(&mut self) -> bool {
        let revoked = match &*self.peer.borrow() {
            Peer::Device { revoked, .. } => revoked.has_changed().is_err(),
            Peer::Pairing { .. } => false,
        };
        if revoked {
            self.remove().await;
            return true;
        }
        false
    }

    async fn remove(&mut self) {
        let frame = self.mux.go_away(GoAway::Removed);
        let _ = self.send_frame(&frame).await;
        self.close(REJECTED).await;
    }

    async fn close(&mut self, code: u16) {
        if !self.closed {
            self.closed = true;
            close(&mut self.socket, code).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "contract-fixture")]
    #[tokio::test(start_paused = true)]
    async fn pairing_replay_expires_without_another_request() {
        let directory = tempfile::tempdir().unwrap();
        let now = now_ms().unwrap();
        let key = HostKey::from_private(&[1; 32]).unwrap();
        let devices = DeviceStore::open(directory.path(), now).unwrap();
        let (_, control) = router(
            key,
            devices,
            Endpoints::new("127.0.0.1:1".parse().unwrap(), None, None),
            |_| async {},
        );

        let invitation = control.open_pairing().unwrap();
        let token = invitation["token"].as_str().unwrap();
        let request = Some("pairing-expiry-test");
        {
            let mut store = control.0.store.lock().unwrap();
            let first = store
                .devices
                .redeem_pairing(token, "Phone", request, None, now)
                .unwrap();
            let replay = store
                .devices
                .redeem_pairing(token, "Phone", request, None, now)
                .unwrap();
            assert_eq!(first.receipt.token(), replay.receipt.token());
        }

        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_secs(121)).await;
        let mut store = control.0.store.lock().unwrap();
        // Wall clock stays fixed while Tokio advances the timer.
        assert!(matches!(
            store
                .devices
                .redeem_pairing(token, "Phone", request, None, now),
            Err(crate::devices::PairingError::NotOpen)
        ));
    }

    #[test]
    fn only_the_expected_pong_clears_the_deadline_and_preserves_ping_cadence() {
        let start = Instant::now();
        let mut keepalive = Keepalive::new(start);
        let first_due = start + PING_INTERVAL;
        assert_eq!(keepalive.due, first_due);
        let first = keepalive.tick(first_due).unwrap();
        keepalive.pong(first.wrapping_add(1));
        assert_eq!(keepalive.due, first_due + PONG_TIMEOUT);
        assert_eq!(keepalive.tick(keepalive.due), Err(GOING_AWAY));
        keepalive.pong(first);
        assert_eq!(keepalive.due, first_due + PING_INTERVAL);
        assert_ne!(keepalive.tick(keepalive.due).unwrap(), first);
    }
}
