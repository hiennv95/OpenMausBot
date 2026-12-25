//! One GET to raw.githubusercontent.com, answered as pinned Node's `fetchBody` (`server/share-github.ts`) answers it: a
//! redirect is an error (`redirect: "error"`), 404 is "not there", any other answer outside 2xx is an error carrying its
//! status, and a body over the cap is refused whether the header declares it or not. The whole exchange is bounded in time.
//!
//! Security invariant: the address is raw.githubusercontent.com over TLS verified against the Mozilla roots Node bundles
//! (`webpki-roots`); the certificate and the host name are always checked and nothing turns that off or falls back to plain
//! http. No cookie, token or other credential is ever sent. The only other destination is, in the contract fixture and in
//! unit tests alone, `http://127.0.0.1:<port>`; the release build contains no code that reads a setting for it.
use super::reply;
use axum::body::Body;
use futures_util::StreamExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto};

const RAW_HOST: &str = "raw.githubusercontent.com";
#[cfg(feature = "contract-fixture")]
const STAND_IN_SETTING: &str = "OMB_TEST_GITHUB_RAW";

pub enum Target {
    Real,
    #[cfg(any(test, feature = "contract-fixture"))]
    Local(u16),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// No answer: not reachable, not secure, a redirect, a broken or late answer.
    Unreachable,
    Status(u16),
    TooLarge,
}

struct Dial {
    host: String,
    port: u16,
    authority: String,
    tls: bool,
}

#[cfg(any(test, feature = "contract-fixture"))]
fn stand_in(value: Option<&str>) -> Option<u16> {
    let digits = value?.strip_prefix("http://127.0.0.1:")?;
    if digits.is_empty()
        || digits.len() > 5
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

#[cfg(feature = "contract-fixture")]
fn for_setting(value: Option<&str>) -> Target {
    stand_in(value).map_or(Target::Real, Target::Local)
}

impl Target {
    #[cfg(feature = "contract-fixture")]
    pub fn current() -> Target {
        for_setting(std::env::var(STAND_IN_SETTING).ok().as_deref())
    }

    #[cfg(not(feature = "contract-fixture"))]
    pub fn current() -> Target {
        Target::Real
    }

    fn dial(&self) -> Dial {
        match self {
            Target::Real => Dial {
                host: RAW_HOST.to_owned(),
                port: 443,
                authority: RAW_HOST.to_owned(),
                tls: true,
            },
            #[cfg(any(test, feature = "contract-fixture"))]
            Target::Local(port) => Dial {
                host: "127.0.0.1".to_owned(),
                port: *port,
                authority: format!("127.0.0.1:{port}"),
                tls: false,
            },
        }
    }
}

fn mozilla() -> Result<&'static TlsConnector, Failure> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // rustls 0.23.49 deprecates the ring provider's `default_provider` because it has no post-quantum key exchange; ring is
        // the provider this build carries, and aws-lc is not built.
        #[allow(deprecated)]
        let provider = Arc::new(crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Some(TlsConnector::from(Arc::new(config)))
    })
    .as_ref()
    .ok_or(Failure::Unreachable)
}

/// The body at `path` on the target (`None` for 404), at most `max` bytes. `accept` is the `accept` header.
pub async fn get(
    target: &Target,
    path: &str,
    accept: &str,
    max: i64,
    within: Duration,
) -> Result<Option<Vec<u8>>, Failure> {
    let at = target.dial();
    let request = hyper::Request::builder()
        .method("GET")
        .uri(path)
        .header("host", at.authority.as_str())
        .header("accept", accept)
        .header("accept-encoding", "identity")
        .header("connection", "close")
        .body(Body::empty())
        .map_err(|_| Failure::Unreachable)?;
    let exchange = async {
        let stream = TcpStream::connect((at.host.as_str(), at.port))
            .await
            .map_err(|_| Failure::Unreachable)?;
        if !at.tls {
            return talk(stream, request, max).await;
        }
        let name = ServerName::try_from(at.host.clone()).map_err(|_| Failure::Unreachable)?;
        let secured = mozilla()?
            .connect(name, stream)
            .await
            .map_err(|_| Failure::Unreachable)?;
        talk(secured, request, max).await
    };
    tokio::time::timeout(within, exchange)
        .await
        .map_err(|_| Failure::Unreachable)?
}

async fn talk<S>(
    stream: S,
    request: hyper::Request<Body>,
    max: i64,
) -> Result<Option<Vec<u8>>, Failure>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Failure::Unreachable)?;
    let reading = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Failure::Unreachable)?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(Failure::Unreachable);
        }
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(Failure::Status(status));
        }
        let declared = response
            .headers()
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(reply::declared_length)
            .unwrap_or(0);
        if i128::from(declared) > i128::from(max) {
            return Err(Failure::TooLarge);
        }
        let mut stream = Body::new(response.into_body()).into_data_stream();
        let mut body = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Failure::Unreachable)?;
            if i128::try_from(body.len() + chunk.len()).unwrap_or(i128::MAX) > i128::from(max) {
                return Err(Failure::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    };
    tokio::pin!(connection);
    tokio::pin!(reading);
    tokio::select! {
        biased;
        reply = &mut reading => reply,
        _ = &mut connection => reading.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const WITHIN: Duration = Duration::from_secs(5);

    struct Far {
        port: u16,
        seen: Arc<Mutex<Vec<String>>>,
    }

    async fn far(reply: Vec<u8>, hold: Option<Duration>) -> Far {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = vec![0; 64 * 1024];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                kept.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                if let Some(hold) = hold {
                    tokio::time::sleep(hold).await;
                }
                let _ = socket.write_all(&reply).await;
                let _ = socket.shutdown().await;
            }
        });
        Far { port, seen }
    }

    async fn ask(far: &Far, max: i64) -> Result<Option<Vec<u8>>, Failure> {
        get(
            &Target::Local(far.port),
            "/a/b%20c",
            "text/plain",
            max,
            WITHIN,
        )
        .await
    }

    fn reply(status: &str, headers: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\nconnection: close\r\n{headers}\r\n{body}").into_bytes()
    }

    #[tokio::test]
    async fn a_request_carries_the_path_and_accept_and_no_credential() {
        let far = far(reply("200 OK", "content-length: 2\r\n", "ok"), None).await;
        assert_eq!(ask(&far, 10).await, Ok(Some(b"ok".to_vec())));
        let seen = far.seen.lock().unwrap();
        let head = seen[0].to_ascii_lowercase();
        assert!(head.starts_with("get /a/b%20c http/1.1\r\n"), "{head}");
        assert!(head.contains(&format!("host: 127.0.0.1:{}\r\n", far.port)));
        assert!(head.contains("accept: text/plain\r\n"));
        for name in ["authorization", "cookie", "proxy-authorization"] {
            assert!(!head.contains(name), "{name}: {head}");
        }
    }

    #[tokio::test]
    async fn not_found_is_none_and_other_answers_outside_2xx_carry_their_status() {
        let missing = far(reply("404 Not Found", "content-length: 0\r\n", ""), None).await;
        assert_eq!(ask(&missing, 10).await, Ok(None));
        for status in [
            "400 Bad Request",
            "403 Forbidden",
            "429 Too Many Requests",
            "500 Server Error",
            "304 Not Modified",
            "300 Multiple",
        ] {
            let far = far(reply(status, "content-length: 0\r\n", ""), None).await;
            let code: u16 = status[..3].parse().unwrap();
            assert_eq!(ask(&far, 10).await, Err(Failure::Status(code)), "{status}");
        }
    }

    #[tokio::test]
    async fn a_redirect_is_an_error_and_is_never_followed() {
        for status in [
            "301 Moved",
            "302 Found",
            "303 See Other",
            "307 Temporary",
            "308 Permanent",
        ] {
            let with = far(
                reply(
                    status,
                    "location: http://127.0.0.1:9/x\r\ncontent-length: 0\r\n",
                    "",
                ),
                None,
            )
            .await;
            assert_eq!(ask(&with, 10).await, Err(Failure::Unreachable), "{status}");
            let without = far(reply(status, "content-length: 0\r\n", ""), None).await;
            assert_eq!(
                ask(&without, 10).await,
                Err(Failure::Unreachable),
                "{status} without a location"
            );
            assert_eq!(with.seen.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn a_body_over_the_cap_is_refused_declared_or_not() {
        let declared = far(reply("200 OK", "content-length: 100\r\n", ""), None).await;
        assert_eq!(ask(&declared, 10).await, Err(Failure::TooLarge));
        let undeclared = far(reply("200 OK", "", "01234567890123456789"), None).await;
        assert_eq!(ask(&undeclared, 10).await, Err(Failure::TooLarge));
        let chunked = far(
            reply(
                "200 OK",
                "transfer-encoding: chunked\r\n",
                "14\r\n01234567890123456789\r\n0\r\n\r\n",
            ),
            None,
        )
        .await;
        assert_eq!(ask(&chunked, 10).await, Err(Failure::TooLarge));
        let exact = far(reply("200 OK", "", "0123456789"), None).await;
        assert_eq!(ask(&exact, 10).await, Ok(Some(b"0123456789".to_vec())));
        let empty = far(reply("200 OK", "content-length: 0\r\n", ""), None).await;
        assert_eq!(ask(&empty, 0).await, Ok(Some(Vec::new())));
        assert_eq!(ask(&empty, -1).await, Err(Failure::TooLarge));
    }

    #[tokio::test]
    async fn a_size_is_checked_only_for_an_answer_that_is_read() {
        let missing = far(
            reply("404 Not Found", "content-length: 9999999\r\n", ""),
            None,
        )
        .await;
        assert_eq!(ask(&missing, 10).await, Ok(None));
        let broken = far(
            reply("500 Server Error", "content-length: 9999999\r\n", ""),
            None,
        )
        .await;
        assert_eq!(ask(&broken, 10).await, Err(Failure::Status(500)));
    }

    #[tokio::test]
    async fn a_silent_place_and_a_closed_port_are_unreachable() {
        let silent = far(
            reply("200 OK", "content-length: 0\r\n", ""),
            Some(Duration::from_secs(5)),
        )
        .await;
        let late = get(
            &Target::Local(silent.port),
            "/",
            "*/*",
            10,
            Duration::from_millis(200),
        )
        .await;
        assert_eq!(late, Err(Failure::Unreachable));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert_eq!(
            get(&Target::Local(port), "/", "*/*", 10, WITHIN).await,
            Err(Failure::Unreachable)
        );
    }

    #[tokio::test]
    async fn an_answer_that_stops_short_is_unreachable() {
        let short = far(reply("200 OK", "content-length: 50\r\n", "only this"), None).await;
        assert_eq!(ask(&short, 100).await, Err(Failure::Unreachable));
    }

    #[test]
    fn the_real_target_is_the_raw_host_over_tls_on_443() {
        let dial = Target::Real.dial();
        assert_eq!(
            (
                dial.host.as_str(),
                dial.port,
                dial.authority.as_str(),
                dial.tls
            ),
            (
                "raw.githubusercontent.com",
                443,
                "raw.githubusercontent.com",
                true
            )
        );
    }

    #[test]
    fn a_stand_in_is_http_on_127_0_0_1_with_a_port_and_nothing_else() {
        assert_eq!(stand_in(Some("http://127.0.0.1:4100")), Some(4100));
        assert_eq!(stand_in(Some("http://127.0.0.1:1")), Some(1));
        assert_eq!(stand_in(Some("http://127.0.0.1:65535")), Some(65535));
        for refused in [
            None,
            Some(""),
            Some("http://127.0.0.1"),
            Some("http://127.0.0.1:"),
            Some("http://127.0.0.1:0"),
            Some("http://127.0.0.1:04100"),
            Some("http://127.0.0.1:65536"),
            Some("http://127.0.0.1:123456"),
            Some("http://127.0.0.1:41x"),
            Some("http://127.0.0.1:4100/"),
            Some("http://127.0.0.1:4100/x"),
            Some("http://127.0.0.1:4100?x"),
            Some("http://127.0.0.1:4100#x"),
            Some(" http://127.0.0.1:4100"),
            Some("http://127.0.0.1:4100 "),
            Some("http://localhost:4100"),
            Some("http://127.0.0.2:4100"),
            Some("http://[::1]:4100"),
            Some("http://0.0.0.0:4100"),
            Some("http://user@127.0.0.1:4100"),
            Some("https://127.0.0.1:4100"),
            Some("HTTP://127.0.0.1:4100"),
            Some("http://10.0.0.1:4100"),
            Some("https://raw.githubusercontent.com"),
        ] {
            assert_eq!(stand_in(refused), None, "{refused:?}");
        }
    }

    #[cfg(not(feature = "contract-fixture"))]
    #[test]
    fn the_release_build_ignores_a_stand_in_setting() {
        if std::env::var_os("OMB_TEST_GITHUB_RAW").is_some() {
            assert!(matches!(Target::current(), Target::Real));
            return;
        }
        let name = format!(
            "{}::the_release_build_ignores_a_stand_in_setting",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--test-threads=1"])
            .env("OMB_TEST_GITHUB_RAW", "http://127.0.0.1:4100")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{text}"
        );
    }

    #[cfg(feature = "contract-fixture")]
    #[test]
    fn the_contract_fixture_takes_a_stand_in_and_nothing_else() {
        assert!(matches!(
            for_setting(Some("http://127.0.0.1:4100")),
            Target::Local(4100)
        ));
        for refused in [
            None,
            Some("http://localhost:4100"),
            Some("https://127.0.0.1:4100"),
            Some("http://127.0.0.1:4100/"),
        ] {
            assert!(matches!(for_setting(refused), Target::Real), "{refused:?}");
        }
    }
}
