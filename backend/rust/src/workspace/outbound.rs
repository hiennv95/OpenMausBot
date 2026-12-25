//! One bounded HTTP exchange from the sign-in routes: https verified against the Mozilla roots Node bundles
//! (`webpki-roots`), or plain http to this computer only. A redirect is returned as an answer, never followed.
//!
//! Security invariant: a token goes only into the header or form of the one request to the address asked, never into a
//! log, an error or an answer.
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method};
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

const CONNECT: Duration = Duration::from_secs(10);

pub(super) struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    /// None when the body was larger than asked for, or did not arrive whole.
    pub body: Option<Bytes>,
}

/// A fixture build's stand-in for an outside service: `http://127.0.0.1:<port>`, nothing else. A release build has no
/// such function.
#[cfg(feature = "contract-fixture")]
pub(super) fn stand_in(value: &str) -> Option<Url> {
    let url = Url::parse(value.trim()).ok()?;
    (url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn reachable(url: &Url) -> Option<(String, u16, bool)> {
    let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "https" => Some((host, url.port().unwrap_or(443), true)),
        "http" if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") => {
            Some((host, url.port().unwrap_or(80), false))
        }
        _ => None,
    }
}

fn mozilla() -> Option<&'static TlsConnector> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // rustls 0.23.49 deprecates the ring provider's `default_provider`; ring is the provider this build carries.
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
}

/// Err(()) when nothing came back: an address this module may not reach, no connection, no answer in time.
pub(super) async fn exchange(
    url: &Url,
    method: Method,
    headers: &[(&str, String)],
    body: Vec<u8>,
    limit: usize,
    within: Duration,
) -> Result<Answer, ()> {
    let (host, port, tls) = reachable(url).ok_or(())?;
    let authority = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().ok_or(())?),
        None => url.host_str().ok_or(())?.to_owned(),
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let mut request = hyper::Request::builder()
        .method(method)
        .uri(target)
        .header("host", authority)
        .header("connection", "close");
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let request = request.body(Body::from(body)).map_err(|_| ())?;
    let run = async {
        let stream = tokio::time::timeout(CONNECT, TcpStream::connect((host.as_str(), port)))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if !tls {
            return talk(stream, request, limit).await;
        }
        let name = ServerName::try_from(host.clone()).map_err(|_| ())?;
        let secured = mozilla()
            .ok_or(())?
            .connect(name, stream)
            .await
            .map_err(|_| ())?;
        talk(secured, request, limit).await
    };
    tokio::time::timeout(within, run).await.map_err(|_| ())?
}

async fn talk<S>(stream: S, request: hyper::Request<Body>, limit: usize) -> Result<Answer, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| ())?;
    let reading = async {
        let response = sender.send_request(request).await.map_err(|_| ())?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = to_bytes(Body::new(response.into_body()), limit).await.ok();
        Ok::<_, ()>(Answer {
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

#[cfg(all(test, feature = "contract-fixture"))]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_is_http_on_127_0_0_1_with_a_port_and_nothing_else() {
        for taken in ["http://127.0.0.1:4100", " http://127.0.0.1:4100/ "] {
            assert_eq!(
                stand_in(taken).unwrap().as_str(),
                "http://127.0.0.1:4100/",
                "{taken}"
            );
        }
        for refused in [
            "https://127.0.0.1:4100",
            "http://127.0.0.1",
            "http://localhost:4100",
            "http://[::1]:4100",
            "http://127.0.0.2:4100",
            "http://127.0.0.1:4100/api",
            "http://127.0.0.1:4100/?x=1",
            "http://127.0.0.1:4100/#x",
            "http://user:pw@127.0.0.1:4100",
            "http://api.github.com:4100",
            "",
        ] {
            assert!(stand_in(refused).is_none(), "{refused}");
        }
    }
}
