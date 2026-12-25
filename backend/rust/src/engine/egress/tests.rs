use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Rules keyed by the exact `host:port` text the proxy passes on.
struct Listed(HashMap<String, Reach>);

impl Listed {
    fn of(entries: &[(&str, Reach)]) -> Self {
        Self(
            entries
                .iter()
                .map(|(target, reach)| ((*target).to_owned(), *reach))
                .collect(),
        )
    }
}

impl EgressRules for Listed {
    fn reach(&self, host: &str, port: u16) -> Option<Reach> {
        self.0.get(&format!("{host}:{port}")).copied()
    }
}

/// A fake upstream on loopback that echoes bytes and counts the connections it accepted.
struct Upstream {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

async fn upstream() -> Upstream {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let (mut reader, mut writer) = stream.split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            });
        }
    });
    Upstream { port, accepted }
}

struct Running {
    address: SocketAddr,
    url: String,
    token: String,
}

async fn start(rules: Listed) -> Running {
    let proxy = EgressProxy::bind(rules).await.unwrap();
    let address = proxy.address().unwrap();
    let url = proxy.proxy_url().unwrap().to_string();
    let token = proxy.token.as_str().to_owned();
    tokio::spawn(proxy.serve());
    Running {
        address,
        url,
        token,
    }
}

fn basic(user: &str, token: &str) -> String {
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        STANDARD.encode(format!("{user}:{token}"))
    )
}

/// A wait that fails the test instead of hanging it.
async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("the proxy answered within 5 s")
}

/// Sends a raw head (and anything after it) and returns the status line and the stream.
async fn ask(proxy: SocketAddr, raw: &[u8]) -> (String, TcpStream) {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(raw).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if within(stream.read(&mut byte)).await.unwrap() == 0 {
            break;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    (head.lines().next().unwrap_or_default().to_owned(), stream)
}

async fn connect_request(proxy: &Running, target: &str) -> (String, TcpStream) {
    let raw = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{}\r\n",
        basic("bot", &proxy.token)
    );
    ask(proxy.address, raw.as_bytes()).await
}

#[tokio::test]
async fn a_listed_endpoint_is_tunnelled_with_bytes_sent_before_the_reply() {
    let upstream = upstream().await;
    let target = format!("127.0.0.1:{}", upstream.port);
    let proxy = start(Listed::of(&[(&target, Reach::Internal)])).await;
    let raw = format!(
        "CONNECT {target} HTTP/1.1\r\n{}\r\nearly-bytes",
        basic("bot", &proxy.token)
    );
    let (status, mut stream) = ask(proxy.address, raw.as_bytes()).await;
    assert_eq!(status, "HTTP/1.1 200 Connection Established");
    let mut early = [0u8; 11];
    within(stream.read_exact(&mut early)).await.unwrap();
    assert_eq!(&early, b"early-bytes");
    stream.write_all(b"after").await.unwrap();
    let mut after = [0u8; 5];
    within(stream.read_exact(&mut after)).await.unwrap();
    assert_eq!(&after, b"after");
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_request_without_the_token_is_refused_before_any_connection() {
    let upstream = upstream().await;
    let target = format!("127.0.0.1:{}", upstream.port);
    let proxy = start(Listed::of(&[(&target, Reach::Internal)])).await;
    let wrong = "0".repeat(64);
    for auth in [
        String::new(),
        basic("bot", &wrong),
        basic("bot", &proxy.token[..63]),
        format!("Proxy-Authorization: Bearer {}\r\n", proxy.token),
        format!(
            "Authorization: Basic {}\r\n",
            STANDARD.encode(format!("bot:{}", proxy.token))
        ),
        "Proxy-Authorization: Basic !!!\r\n".to_owned(),
        format!(
            "Proxy-Authorization: Basic {}\r\n",
            STANDARD.encode(&proxy.token)
        ),
    ] {
        let raw = format!("CONNECT {target} HTTP/1.1\r\n{auth}\r\n");
        let (status, _) = ask(proxy.address, raw.as_bytes()).await;
        assert_eq!(
            status, "HTTP/1.1 407 Proxy Authentication Required",
            "{auth:?}"
        );
    }
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_token_is_accepted_under_any_user_name_and_header_case() {
    let upstream = upstream().await;
    let target = format!("127.0.0.1:{}", upstream.port);
    let proxy = start(Listed::of(&[(&target, Reach::Internal)])).await;
    let raw = format!(
        "CONNECT {target} HTTP/1.1\r\nproxy-authorization: basic {}\r\n\r\n",
        STANDARD.encode(format!("someone:{}", proxy.token))
    );
    let (status, _) = ask(proxy.address, raw.as_bytes()).await;
    assert_eq!(status, "HTTP/1.1 200 Connection Established");
}

#[tokio::test]
async fn an_unlisted_host_or_port_is_refused_before_any_connection() {
    let upstream = upstream().await;
    let listed = format!("127.0.0.1:{}", upstream.port);
    let proxy = start(Listed::of(&[(&listed, Reach::Internal)])).await;
    for target in [
        format!("localhost:{}", upstream.port),
        format!("127.0.0.2:{}", upstream.port),
        format!("[::1]:{}", upstream.port),
        format!("127.0.0.1:{}", upstream.port.wrapping_add(1).max(1)),
        "models.example.com:443".to_owned(),
    ] {
        let (status, _) = connect_request(&proxy, &target).await;
        assert_eq!(status, "HTTP/1.1 403 Forbidden", "{target}");
    }
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_public_rule_never_reaches_an_internal_address() {
    let upstream = upstream().await;
    let literal = format!("127.0.0.1:{}", upstream.port);
    let named = format!("localhost:{}", upstream.port);
    let mapped = format!("[::ffff:127.0.0.1]:{}", upstream.port);
    let proxy = start(Listed::of(&[
        (&literal, Reach::Public),
        (&named, Reach::Public),
        (&mapped.replace(['[', ']'], ""), Reach::Public),
    ]))
    .await;
    for target in [&literal, &named, &mapped] {
        let (status, _) = connect_request(&proxy, target).await;
        assert_eq!(status, "HTTP/1.1 403 Forbidden", "{target}");
    }
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_connect_is_served() {
    let proxy = start(Listed::of(&[])).await;
    for method in ["GET", "POST", "connect", "HEAD"] {
        let raw = format!(
            "{method} http://models.example.com/ HTTP/1.1\r\n{}\r\n",
            basic("bot", &proxy.token)
        );
        let (status, _) = ask(proxy.address, raw.as_bytes()).await;
        assert_eq!(status, "HTTP/1.1 405 Method Not Allowed", "{method}");
    }
}

#[tokio::test]
async fn a_malformed_request_is_refused() {
    let proxy = start(Listed::of(&[("models.example.com:443", Reach::Public)])).await;
    for target in [
        "models.example.com",
        "models.example.com:",
        "models.example.com:0",
        "models.example.com:70000",
        "models.example.com:+443",
        "user@models.example.com:443",
        "models.example.com:443/path",
        "::1:443",
        "[::1]443",
        ":443",
    ] {
        let (status, _) = connect_request(&proxy, target).await;
        assert_eq!(status, "HTTP/1.1 400 Bad Request", "{target}");
    }
    for raw in [
        "CONNECT models.example.com:443\r\n\r\n".to_owned(),
        "CONNECT models.example.com:443 HTTP/2\r\n\r\n".to_owned(),
        format!(
            "CONNECT models.example.com:443 HTTP/1.1\r\nno colon here\r\n{}\r\n",
            basic("bot", &proxy.token)
        ),
    ] {
        let (status, _) = ask(proxy.address, raw.as_bytes()).await;
        assert_eq!(status, "HTTP/1.1 400 Bad Request", "{raw:?}");
    }
}

#[tokio::test]
async fn an_oversized_head_is_refused() {
    let proxy = start(Listed::of(&[])).await;
    let raw = format!(
        "CONNECT models.example.com:443 HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
        "a".repeat(MAX_HEAD)
    );
    let (status, _) = ask(proxy.address, raw.as_bytes()).await;
    assert_eq!(status, "HTTP/1.1 431 Request Header Fields Too Large");
}

#[tokio::test]
async fn an_unreachable_listed_endpoint_answers_bad_gateway() {
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target = format!("127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    let proxy = start(Listed::of(&[(&target, Reach::Internal)])).await;
    let (status, _) = connect_request(&proxy, &target).await;
    assert_eq!(status, "HTTP/1.1 502 Bad Gateway");
}

#[tokio::test]
async fn the_token_is_fresh_per_proxy_and_never_printed() {
    let first = EgressProxy::bind(Listed::of(&[])).await.unwrap();
    let second = EgressProxy::bind(Listed::of(&[])).await.unwrap();
    assert_eq!(first.token.len(), 64);
    assert_ne!(first.token.as_str(), second.token.as_str());
    assert!(!format!("{first:?}").contains(first.token.as_str()));
    let url = first.proxy_url().unwrap();
    assert!(url.starts_with("http://bot:"));
    assert!(url.contains(first.token.as_str()));
    assert!(first.address().unwrap().ip().is_loopback());
}

#[tokio::test]
async fn another_proxys_token_does_not_open_this_one() {
    let upstream = upstream().await;
    let target = format!("127.0.0.1:{}", upstream.port);
    let mine = start(Listed::of(&[(&target, Reach::Internal)])).await;
    let other = start(Listed::of(&[])).await;
    let raw = format!(
        "CONNECT {target} HTTP/1.1\r\n{}\r\n",
        basic("bot", &other.token)
    );
    let (status, _) = ask(mine.address, raw.as_bytes()).await;
    assert_eq!(status, "HTTP/1.1 407 Proxy Authentication Required");
    assert_eq!(upstream.accepted.load(Ordering::SeqCst), 0);
    assert!(mine.url.contains(&mine.token));
}

#[test]
fn internal_addresses_are_recognised() {
    for internal in [
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.8",
        "172.16.4.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "100.127.255.255",
        "0.0.0.0",
        "0.1.2.3",
        "255.255.255.255",
        "240.0.0.1",
        "224.0.0.1",
        "192.0.2.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.7",
        "203.0.113.9",
        "::1",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::127.0.0.1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "2001:db8::1",
        "64:ff9b::808:808",
    ] {
        assert!(is_internal_address(internal.parse().unwrap()), "{internal}");
    }
    for public in [
        "93.184.215.14",
        "8.8.8.8",
        "172.32.0.1",
        "100.128.0.1",
        "198.20.0.1",
        "2606:4700::1111",
        "::ffff:8.8.8.8",
    ] {
        assert!(!is_internal_address(public.parse().unwrap()), "{public}");
    }
}

#[test]
fn authorities_parse_only_host_and_port() {
    assert_eq!(
        authority("models.example.com:443"),
        Some(("models.example.com", 443))
    );
    assert_eq!(authority("[::1]:8443"), Some(("::1", 8443)));
    assert_eq!(authority("127.0.0.1:11434"), Some(("127.0.0.1", 11434)));
    for bad in [
        "a:0", "a:65536", "a", "[::1]", "a@b:1", "a:1/x", "::1:1", ":1", "a:-1",
    ] {
        assert_eq!(authority(bad), None, "{bad}");
    }
}
