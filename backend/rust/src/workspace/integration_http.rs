//! One request from an integration to an outside service, over https verified against the Mozilla roots Node bundles
//! (`webpki-roots`), or plain http to the address a caller was given. In a `contract-fixture` build an https address
//! named in the test redirect map goes to its stand-in instead; a release build has no map.
//!
//! Security invariant: a sign-in goes only in the headers of the one request to the address given, never into an error
//! or a log; certificate and host name checks cannot be turned off; a redirect is answered to the caller, never
//! followed; every request is bounded in time and every answer in size.
use super::integration_base::Redirects;
use axum::body::{Body, Bytes};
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
use url::Url;

pub const CONNECT: Duration = Duration::from_secs(10);
pub const WITHIN: Duration = Duration::from_secs(30);
pub const ANSWER_MAX: usize = 4 * 1024 * 1024;

pub struct Call<'a> {
    pub method: hyper::Method,
    pub url: &'a str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    pub within: Duration,
    pub limit: usize,
    /// Ends the reading once what has come so far is enough, for a server that keeps an event stream open.
    pub until: Option<&'a (dyn Fn(&[u8]) -> bool + Send + Sync)>,
}

impl<'a> Call<'a> {
    pub fn new(method: hyper::Method, url: &'a str) -> Self {
        Call {
            method,
            url,
            headers: Vec::new(),
            body: Vec::new(),
            within: WITHIN,
            limit: ANSWER_MAX,
            until: None,
        }
    }
}

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }
}

/// Why no answer came. None of them carries the address's query, a header or the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Address,
    Unreachable,
    Insecure,
    Timeout,
    TooLarge,
    Broken,
}

struct Dialed {
    host: String,
    port: u16,
    authority: String,
    tls: bool,
}

fn dialed(url: &Url, redirects: &Redirects) -> Result<Dialed, Failure> {
    if let Some(at) = redirects.for_url(url) {
        return Ok(Dialed {
            host: at.host().to_owned(),
            port: at.port(),
            authority: format!("{}:{}", at.host(), at.port()),
            tls: false,
        });
    }
    let tls = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(Failure::Address),
    };
    let host = url.host_str().ok_or(Failure::Address)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Failure::Address);
    }
    let port = url.port_or_known_default().ok_or(Failure::Address)?;
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Ok(Dialed {
        host: host.trim_matches(['[', ']']).to_owned(),
        port,
        authority,
        tls,
    })
}

fn mozilla() -> Result<&'static TlsConnector, Failure> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // rustls 0.23.49 deprecates the ring provider's `default_provider` because it has no post-quantum key exchange;
        // ring is the provider this build carries, and aws-lc is not built.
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
    .ok_or(Failure::Insecure)
}

/// Sends `call` and reads its whole answer, whatever its status.
pub async fn send(call: Call<'_>) -> Result<Answer, Failure> {
    send_with(Redirects::from_env(), call).await
}

pub(crate) async fn send_with(redirects: &Redirects, call: Call<'_>) -> Result<Answer, Failure> {
    let url = Url::parse(call.url).map_err(|_| Failure::Address)?;
    let at = dialed(&url, redirects)?;
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let mut request = hyper::Request::builder()
        .method(call.method)
        .uri(target)
        .header("host", &at.authority)
        .header("connection", "close");
    for (name, value) in call.headers {
        request = request.header(name, value);
    }
    let request = request
        .body(Body::from(call.body))
        .map_err(|_| Failure::Address)?;
    let (limit, until) = (call.limit, call.until);
    let exchange = async {
        let stream = tokio::time::timeout(CONNECT, TcpStream::connect((at.host.as_str(), at.port)))
            .await
            .map_err(|_| Failure::Timeout)?
            .map_err(|_| Failure::Unreachable)?;
        if !at.tls {
            return talk(stream, request, limit, until).await;
        }
        let name = ServerName::try_from(at.host.clone()).map_err(|_| Failure::Address)?;
        let secured = tokio::time::timeout(CONNECT, mozilla()?.connect(name, stream))
            .await
            .map_err(|_| Failure::Timeout)?
            .map_err(|_| Failure::Insecure)?;
        talk(secured, request, limit, until).await
    };
    tokio::time::timeout(call.within, exchange)
        .await
        .map_err(|_| Failure::Timeout)?
}

async fn talk<S>(
    stream: S,
    request: hyper::Request<Body>,
    limit: usize,
    until: Option<&(dyn Fn(&[u8]) -> bool + Send + Sync)>,
) -> Result<Answer, Failure>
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
        let headers = response.headers().clone();
        let declared = response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
        if declared.is_some_and(|length| length > limit as u64) {
            return Err(Failure::TooLarge);
        }
        let mut stream = Body::new(response.into_body()).into_data_stream();
        let mut body = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Failure::Broken)?;
            if body.len() + chunk.len() > limit {
                return Err(Failure::TooLarge);
            }
            body.extend_from_slice(&chunk);
            if until.is_some_and(|enough| enough(&body)) {
                break;
            }
        }
        let body = Bytes::from(body);
        Ok(Answer {
            status,
            headers,
            body,
        })
    };
    tokio::pin!(connection);
    tokio::pin!(reading);
    tokio::select! {
        biased;
        answer = &mut reading => answer,
        _ = &mut connection => reading.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct Far {
        origin: String,
        seen: Arc<Mutex<Vec<String>>>,
    }

    async fn far(reply: &'static [u8], hold: Option<Duration>) -> Far {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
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
                let _ = socket.write_all(reply).await;
                let _ = socket.shutdown().await;
            }
        });
        Far { origin, seen }
    }

    #[cfg(feature = "contract-fixture")]
    fn redirect_to(far: &Far, host: &str) -> Redirects {
        Redirects::parse(&format!(r#"{{"{host}":"{}"}}"#, far.origin)).unwrap()
    }

    const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}";

    #[cfg(feature = "contract-fixture")]
    #[tokio::test]
    async fn an_https_host_in_the_map_is_asked_at_its_stand_in_over_plain_http() {
        let far = far(OK, None).await;
        let map = redirect_to(&far, "api.netlify.com");
        let mut call = Call::new(
            hyper::Method::DELETE,
            "https://api.netlify.com/api/v1/sites/a%20b?x=1",
        );
        call.headers
            .push(("authorization", "Bearer omb_fake_netlify".into()));
        let answer = send_with(&map, call).await.unwrap();
        assert_eq!(answer.status, 200);
        assert_eq!(&answer.body[..], b"{\"ok\":true}");
        let seen = far.seen.lock().unwrap();
        assert!(
            seen[0].starts_with("DELETE /api/v1/sites/a%20b?x=1 HTTP/1.1\r\n"),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains("authorization: Bearer omb_fake_netlify\r\n"));
        assert!(seen[0].contains(&format!(
            "host: {}\r\n",
            far.origin.trim_start_matches("http://")
        )));
    }

    #[tokio::test]
    async fn a_refusal_is_an_answer_and_a_redirect_is_not_followed() {
        let refused = far(
            b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 2\r\n\r\n{}",
            None,
        )
        .await;
        let answer = send_with(
            &Redirects::default(),
            Call::new(hyper::Method::GET, &refused.origin),
        )
        .await
        .unwrap();
        assert_eq!(answer.status, 401);
        let moved = far(
            b"HTTP/1.1 302 Found\r\nlocation: https://evil.example/\r\ncontent-length: 0\r\n\r\n",
            None,
        )
        .await;
        let answer = send_with(
            &Redirects::default(),
            Call::new(hyper::Method::GET, &moved.origin),
        )
        .await
        .unwrap();
        assert_eq!(answer.status, 302);
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_refused_declared_or_not() {
        let declared = far(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n", None).await;
        let mut call = Call::new(hyper::Method::GET, &declared.origin);
        call.limit = 10;
        assert_eq!(
            send_with(&Redirects::default(), call).await.unwrap_err(),
            Failure::TooLarge
        );
        let chunked = far(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n14\r\n01234567890123456789\r\n0\r\n\r\n", None).await;
        let mut call = Call::new(hyper::Method::GET, &chunked.origin);
        call.limit = 10;
        assert_eq!(
            send_with(&Redirects::default(), call).await.unwrap_err(),
            Failure::TooLarge
        );
    }

    #[tokio::test]
    async fn a_silent_place_times_out_and_a_closed_port_is_unreachable() {
        let silent = far(OK, Some(Duration::from_secs(5))).await;
        let mut call = Call::new(hyper::Method::GET, &silent.origin);
        call.within = Duration::from_millis(200);
        assert_eq!(
            send_with(&Redirects::default(), call).await.unwrap_err(),
            Failure::Timeout
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert_eq!(
            send_with(
                &Redirects::default(),
                Call::new(hyper::Method::GET, &closed)
            )
            .await
            .unwrap_err(),
            Failure::Unreachable
        );
    }

    #[tokio::test]
    async fn https_never_falls_back_to_plain_http_and_odd_addresses_are_refused() {
        let plain = far(OK, None).await;
        let https = plain.origin.replace("http://", "https://");
        assert_eq!(
            send_with(&Redirects::default(), Call::new(hyper::Method::GET, &https))
                .await
                .unwrap_err(),
            Failure::Insecure
        );
        assert!(
            plain
                .seen
                .lock()
                .unwrap()
                .iter()
                .all(|text| !text.contains("HTTP/1.1"))
        );
        for odd in [
            "ftp://x.example/",
            "https://user:pw@x.example/",
            "not a url",
        ] {
            assert_eq!(
                send_with(&Redirects::default(), Call::new(hyper::Method::GET, odd))
                    .await
                    .unwrap_err(),
                Failure::Address,
                "{odd}"
            );
        }
    }
}
