//! One streamed HTTP exchange with a provider: https verified against the Mozilla roots Node bundles, plain http only
//! to the addresses `provider` allowed.
//!
//! Security invariant: the key is only in the headers of the request to the address given; a redirect is an error and
//! is never followed; no error text carries the address, a header or a body.
use axum::body::{Body, BodyDataStream, Bytes};
use futures_util::StreamExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::AbortHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto};
use url::Url;

const CONNECT: Duration = Duration::from_secs(10);

/// What `fetch` says of a connection, TLS or redirect failure.
pub(super) const FAILED: &str = "fetch failed";

pub(super) struct Response {
    pub status: u16,
    pub json: bool,
    body: BodyDataStream,
    connection: AbortHandle,
}

impl Drop for Response {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

impl Response {
    /// `Ok(None)` at the end of the body.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, ()> {
        match self.body.next().await {
            None => Ok(None),
            Some(Ok(bytes)) => Ok(Some(bytes)),
            Some(Err(_)) => Err(()),
        }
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

/// Sends one request and returns once the response head is in.
pub(super) async fn send(
    url: &str,
    method: hyper::Method,
    bearer: Option<&str>,
    body: Vec<u8>,
) -> Result<Response, ()> {
    let url = Url::parse(url).map_err(drop)?;
    let tls = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(()),
    };
    let host = url.host_str().ok_or(())?;
    let port = url.port_or_known_default().ok_or(())?;
    let authority = url
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    let mut request = hyper::Request::builder()
        .method(method.clone())
        .uri(url.path())
        .header("host", authority)
        .header("accept", "*/*")
        .header("accept-encoding", "identity")
        .header("user-agent", "node")
        .header("connection", "close");
    if let Some(key) = bearer {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    if method == hyper::Method::POST {
        request = request.header("content-type", "application/json");
    }
    let request = request.body(Body::from(body)).map_err(drop)?;
    let dial = host.trim_matches(['[', ']']);
    let stream = tokio::time::timeout(CONNECT, TcpStream::connect((dial, port)))
        .await
        .map_err(drop)?
        .map_err(drop)?;
    if !tls {
        return exchange(stream, request).await;
    }
    let name = ServerName::try_from(dial.to_owned()).map_err(drop)?;
    let secured = tokio::time::timeout(CONNECT, mozilla().ok_or(())?.connect(name, stream))
        .await
        .map_err(drop)?
        .map_err(drop)?;
    exchange(secured, request).await
}

async fn exchange<S>(stream: S, request: hyper::Request<Body>) -> Result<Response, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(drop)?;
    let connection = tokio::spawn(async move {
        let _ = connection.await;
    })
    .abort_handle();
    let response = match sender.send_request(request).await {
        Ok(response) => response,
        Err(_) => {
            connection.abort();
            return Err(());
        }
    };
    let status = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let json = header("content-type").contains("application/json");
    let encoding = header("content-encoding");
    // `fetch` refuses a redirect; a compressed body would need a decoder this driver does not have.
    if matches!(status, 301 | 302 | 303 | 307 | 308)
        || !(encoding.is_empty() || encoding.eq_ignore_ascii_case("identity"))
    {
        connection.abort();
        return Err(());
    }
    Ok(Response {
        status,
        json,
        body: Body::new(response.into_body()).into_data_stream(),
        connection,
    })
}
