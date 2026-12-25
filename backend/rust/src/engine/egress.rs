//! Per-bot egress proxy (#9726, D1). Seatbelt cannot filter by host name, so a sandboxed engine may reach only its
//! own proxy on loopback, and the proxy opens a tunnel only to a host and port the bot's rules list. Not wired into
//! dispatch yet.
//!
//! Only HTTP `CONNECT` is served: model providers and business APIs are HTTPS, and a tunnel keeps TLS end to end, so
//! the proxy never sees request bodies or credentials. Every request must carry the proxy's own token; another
//! process or another bot's engine on the same machine cannot borrow this bot's allowlist.
//!
//! Security invariant: a target is checked against the rules before any name is resolved, and the resolved
//! addresses are checked again, so a listed public name that resolves to loopback, a private range or another
//! internal address is refused unless the rule itself consents to internal addresses. The tunnel connects to the
//! addresses that were checked, never to a second lookup.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

/// Longest request head the proxy reads before it answers 431.
pub const MAX_HEAD: usize = 8 * 1024;
/// Tunnels one bot may hold open at once; further requests wait for a free slot.
pub const MAX_TUNNELS: usize = 64;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REALM: &str = "omb-egress";

/// Which addresses a listed endpoint may resolve to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Only public addresses; an answer holding any internal address is refused.
    Public,
    /// The owner consented to an internal endpoint, such as a local model server.
    Internal,
}

/// The allowlist of one bot. `None` means the host and port are not listed.
pub trait EgressRules: Send + Sync + 'static {
    fn reach(&self, host: &str, port: u16) -> Option<Reach>;
}

/// Loopback, private, link-local, shared, reserved, documentation and multicast addresses. IPv4-mapped IPv6 is
/// judged as IPv4.
pub fn is_internal_address(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => internal_v4(ip),
        IpAddr::V6(ip) => internal_v6(ip),
    }
}

fn internal_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
}

fn internal_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || segments[0] & 0xfe00 == 0xfc00
        || segments[0] & 0xffc0 == 0xfe80
        || segments[0] & 0xffc0 == 0xfec0
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        || (segments[0] == 0x0064 && segments[1] == 0xff9b)
        || segments[..6].iter().all(|segment| *segment == 0)
}

/// A bound proxy for one bot.
///
/// Security invariant: the token is the only thing that lets a connection use this bot's allowlist, so it is never
/// printed; this type's `Debug` shows only the address.
pub struct EgressProxy<R> {
    listener: TcpListener,
    token: Arc<Zeroizing<String>>,
    rules: Arc<R>,
}

impl<R> fmt::Debug for EgressProxy<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EgressProxy")
            .field("address", &self.listener.local_addr().ok())
            .finish_non_exhaustive()
    }
}

impl<R: EgressRules> EgressProxy<R> {
    /// Binds a fresh loopback port with a fresh random token.
    pub async fn bind(rules: R) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(bytes.as_mut()).map_err(io::Error::other)?;
        let token: Zeroizing<String> =
            Zeroizing::new(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
        Ok(Self {
            listener,
            token: Arc::new(token),
            rules: Arc::new(rules),
        })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// The value for the engine's `HTTPS_PROXY`; it carries the token, so it goes only into the engine's environment.
    pub fn proxy_url(&self) -> io::Result<Zeroizing<String>> {
        let address = self.address()?;
        Ok(Zeroizing::new(format!(
            "http://bot:{}@{address}",
            self.token.as_str()
        )))
    }

    /// Serves until the returned future is dropped.
    pub async fn serve(self) {
        let slots = Arc::new(Semaphore::new(MAX_TUNNELS));
        loop {
            let client = match self.listener.accept().await {
                Ok((client, _)) => client,
                Err(_) => {
                    // Out of descriptors and the like: back off rather than spin.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let Ok(slot) = slots.clone().acquire_owned().await else {
                return;
            };
            let token = self.token.clone();
            let rules = self.rules.clone();
            tokio::spawn(async move {
                let _slot = slot;
                handle(client, &token, rules.as_ref()).await;
            });
        }
    }
}

async fn handle<R: EgressRules + ?Sized>(mut client: TcpStream, token: &str, rules: &R) {
    let Ok(head) = tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut client)).await else {
        return;
    };
    let (head, early) = match head {
        Ok(parts) => parts,
        Err(HeadError::TooLarge) => {
            refuse(&mut client, "431 Request Header Fields Too Large", "").await;
            return;
        }
        Err(HeadError::Closed) => return,
    };
    let tunnel = match admit(&head, token, rules).await {
        Ok(addresses) => addresses,
        Err(refusal) => {
            refuse_with(&mut client, refusal).await;
            return;
        }
    };
    let Some(mut upstream) = connect(&tunnel).await else {
        refuse(&mut client, "502 Bad Gateway", "").await;
        return;
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
        || upstream.write_all(&early).await.is_err()
    {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

enum HeadError {
    TooLarge,
    Closed,
}

/// Reads up to the blank line that ends the head; bytes after it belong to the tunnel.
async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(String, Vec<u8>), HeadError> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let early = buffer.split_off(end + 4);
            buffer.truncate(end);
            let head = String::from_utf8(buffer).map_err(|_| HeadError::Closed)?;
            return Ok((head, early));
        }
        if buffer.len() >= MAX_HEAD {
            return Err(HeadError::TooLarge);
        }
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|_| HeadError::Closed)?;
        if read == 0 {
            return Err(HeadError::Closed);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    BadRequest,
    MethodNotAllowed,
    ProxyAuth,
    Forbidden,
    BadGateway,
}

async fn admit<R: EgressRules + ?Sized>(
    head: &str,
    token: &str,
    rules: &R,
) -> Result<Vec<SocketAddr>, Refusal> {
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or_default();
    let mut parts = request.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::BadRequest);
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Refusal::BadRequest);
    }
    if method != "CONNECT" {
        return Err(Refusal::MethodNotAllowed);
    }
    let mut authorized = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(Refusal::BadRequest);
        };
        if name.trim().eq_ignore_ascii_case("proxy-authorization") {
            authorized = authorized || carries_token(value.trim(), token);
        }
    }
    if !authorized {
        return Err(Refusal::ProxyAuth);
    }
    let (host, port) = authority(target).ok_or(Refusal::BadRequest)?;
    let reach = rules.reach(host, port).ok_or(Refusal::Forbidden)?;
    let addresses = resolve(host, port).await.ok_or(Refusal::BadGateway)?;
    if reach == Reach::Public
        && addresses
            .iter()
            .any(|address| is_internal_address(address.ip()))
    {
        return Err(Refusal::Forbidden);
    }
    Ok(addresses)
}

fn carries_token(value: &str, token: &str) -> bool {
    let Some(encoded) = value
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .map(|(_, rest)| rest.trim())
    else {
        return false;
    };
    let Ok(decoded) = STANDARD.decode(encoded) else {
        return false;
    };
    let decoded = Zeroizing::new(decoded);
    let Some(colon) = decoded.iter().position(|byte| *byte == b':') else {
        return false;
    };
    bool::from(decoded[colon + 1..].ct_eq(token.as_bytes()))
}

/// `host:port` or `[v6]:port`; no user info, path or empty part.
fn authority(target: &str) -> Option<(&str, u16)> {
    if target.contains(['@', '/', '?', '#']) {
        return None;
    }
    let (host, port) = if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':')?)
    } else {
        let (host, port) = target.rsplit_once(':')?;
        if host.contains(':') {
            return None;
        }
        (host, port)
    };
    if host.is_empty() || port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
    Some((host, port))
}

async fn resolve(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(vec![SocketAddr::new(ip.to_canonical(), port)]);
    }
    let found = tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .ok()?
        .ok()?;
    let addresses: Vec<SocketAddr> = found
        .map(|address| SocketAddr::new(address.ip().to_canonical(), address.port()))
        .collect();
    (!addresses.is_empty()).then_some(addresses)
}

async fn connect(addresses: &[SocketAddr]) -> Option<TcpStream> {
    for address in addresses {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await
        {
            return Some(stream);
        }
    }
    None
}

async fn refuse_with<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, refusal: Refusal) {
    match refusal {
        Refusal::BadRequest => refuse(stream, "400 Bad Request", "").await,
        Refusal::MethodNotAllowed => {
            refuse(stream, "405 Method Not Allowed", "Allow: CONNECT\r\n").await;
        }
        Refusal::ProxyAuth => {
            let challenge = format!("Proxy-Authenticate: Basic realm=\"{REALM}\"\r\n");
            refuse(stream, "407 Proxy Authentication Required", &challenge).await;
        }
        Refusal::Forbidden => refuse(stream, "403 Forbidden", "").await,
        Refusal::BadGateway => refuse(stream, "502 Bad Gateway", "").await,
    }
}

async fn refuse<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, status: &str, headers: &str) {
    let reply =
        format!("HTTP/1.1 {status}\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
    // Closing with unread bytes would reset the connection and could drop the reply; read a little first.
    let mut sink = [0u8; 1024];
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let mut left: usize = 64 * 1024;
        while left > 0 {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(read) => left = left.saturating_sub(read),
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests;
