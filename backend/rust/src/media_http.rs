//! One bounded exchange with a voice, picture or clip service. An https address is verified against the Mozilla roots
//! (`bot_link::dial::mozilla`); a redirect is a failure, as Node's `redirect: "error"`.
//!
//! Security invariant: a key travels only in the headers of the one request to the address its caller built; it is never
//! put in a [`Fault`], a log line or an error text.
use crate::bot_link::dial::mozilla;
use axum::body::{Body, to_bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use url::Url;

const CONNECT: Duration = Duration::from_secs(10);

pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: Vec<(&'a str, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fault {
    /// No connection, a refused redirect, or a connection that ended before the answer's head: Node's `fetch failed`.
    Unreachable,
    /// `within` passed.
    TimedOut,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Interrupted {
    /// The connection ended inside the body.
    Cut,
    /// The body passed the limit.
    TooLarge,
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Result<Vec<u8>, Interrupted>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(held, _)| held == name)
            .map(|(_, value)| value.as_str())
    }
}

pub async fn exchange(
    request: Request<'_>,
    within: Duration,
    limit: usize,
) -> Result<Reply, Fault> {
    tokio::time::timeout(within, run(request, limit))
        .await
        .map_err(|_| Fault::TimedOut)?
}

async fn run(request: Request<'_>, limit: usize) -> Result<Reply, Fault> {
    let url = Url::parse(request.url).map_err(|_| Fault::Unreachable)?;
    let tls = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return Err(Fault::Unreachable),
    };
    let host = url.host_str().ok_or(Fault::Unreachable)?.to_owned();
    let port = url.port().unwrap_or(if tls { 443 } else { 80 });
    let bare = host.trim_matches(['[', ']']).to_owned();
    let stream = tokio::time::timeout(CONNECT, TcpStream::connect((bare.as_str(), port)))
        .await
        .map_err(|_| Fault::Unreachable)?
        .map_err(|_| Fault::Unreachable)?;
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    if tls {
        let name = ServerName::try_from(bare).map_err(|_| Fault::Unreachable)?;
        let secured = mozilla()
            .map_err(|_| Fault::Unreachable)?
            .connect(name, stream)
            .await
            .map_err(|_| Fault::Unreachable)?;
        talk(secured, &authority, &target, request, limit).await
    } else {
        talk(stream, &authority, &target, request, limit).await
    }
}

async fn talk<S>(
    stream: S,
    authority: &str,
    target: &str,
    request: Request<'_>,
    limit: usize,
) -> Result<Reply, Fault>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Fault::Unreachable)?;
    let mut built = hyper::Request::builder()
        .method(request.method)
        .uri(target)
        .header("host", authority);
    for (name, value) in &request.headers {
        built = built.header(*name, value);
    }
    let built = built
        .header("connection", "close")
        .body(Body::from(request.body))
        .map_err(|_| Fault::Unreachable)?;
    let reading = async {
        let response = sender
            .send_request(built)
            .await
            .map_err(|_| Fault::Unreachable)?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && headers.iter().any(|(name, _)| name == "location")
        {
            return Err(Fault::Unreachable);
        }
        let body = to_bytes(Body::new(response.into_body()), limit)
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| {
                if std::error::Error::source(&error)
                    .is_some_and(|source| source.to_string().contains("length limit"))
                {
                    Interrupted::TooLarge
                } else {
                    Interrupted::Cut
                }
            });
        Ok(Reply {
            status,
            headers,
            body,
        })
    };
    tokio::pin!(connection);
    tokio::pin!(reading);
    tokio::select! {
        biased;
        reply = &mut reading => reply,
        _ = &mut connection => reading.await,
    }
}
