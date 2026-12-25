use super::{Access, RelayAnswer};
use axum::body::{Body, to_bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;

const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_MAX: usize = 64 * 1024;

/// The push relay: one POST with the installation credential, or none when it could not be reached or there is no
/// account to push as.
pub trait Relay: Send + Sync {
    fn access(&self) -> Option<Access>;
    fn post(
        &self,
        path: &'static str,
        body: &Value,
    ) -> impl Future<Output = Option<RelayAnswer>> + Send;
}

pub struct HttpRelay<A> {
    access: A,
}

impl<A: Fn() -> Option<Access> + Send + Sync> HttpRelay<A> {
    pub fn new(access: A) -> Self {
        Self { access }
    }
}

impl<A: Fn() -> Option<Access> + Send + Sync> Relay for HttpRelay<A> {
    fn access(&self) -> Option<Access> {
        (self.access)()
    }

    fn post(
        &self,
        path: &'static str,
        body: &Value,
    ) -> impl Future<Output = Option<RelayAnswer>> + Send {
        let access = self.access();
        let body = serde_json::to_vec(body).unwrap_or_default();
        async move {
            let access = access?;
            match tokio::time::timeout(RELAY_TIMEOUT, post(&access, path, body)).await {
                Ok(Ok(answer)) => Some(answer),
                Ok(Err(())) | Err(_) => {
                    eprintln!("[phone-push] the relay could not be reached");
                    None
                }
            }
        }
    }
}

async fn post(access: &Access, path: &str, body: Vec<u8>) -> Result<RelayAnswer, ()> {
    let url = url::Url::parse(&access.control_plane).map_err(|_| ())?;
    let tls = url.scheme() == "https";
    let host = url
        .host_str()
        .ok_or(())?
        .trim_matches(['[', ']'])
        .to_owned();
    let port = url.port_or_known_default().ok_or(())?;
    let header = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().ok_or(())?),
        None => url.host_str().ok_or(())?.to_owned(),
    };
    let request = hyper::Request::post(path)
        .header("host", header)
        .header("connection", "close")
        .header("authorization", format!("Bearer {}", access.credential))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .map_err(|_| ())?;
    let stream = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|_| ())?;
    if tls {
        let connector = crate::bot_link::dial::mozilla().map_err(|_| ())?;
        let name = ServerName::try_from(host).map_err(|_| ())?;
        let secured = connector.connect(name, stream).await.map_err(|_| ())?;
        exchange(secured, request).await
    } else {
        exchange(stream, request).await
    }
}

async fn exchange<S>(stream: S, request: hyper::Request<Body>) -> Result<RelayAnswer, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| ())?;
    tokio::spawn(connection);
    let response = sender.send_request(request).await.map_err(|_| ())?;
    let status = response.status().as_u16();
    // Node's `fetch(..., { redirect: "error" })` throws on a redirect, which reads as an unreachable relay.
    if (300..400).contains(&status) {
        return Err(());
    }
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(crate::js_data::number)
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map(|seconds| (seconds * 1_000.0) as u64);
    let payload = to_bytes(Body::new(response.into_body()), ANSWER_MAX)
        .await
        .ok()
        .and_then(|bytes| crate::json_input::from_slice::<Value>(&bytes).ok());
    let code = payload
        .as_ref()
        .and_then(|payload| payload.get("error"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(RelayAnswer {
        status,
        code,
        retry_after_ms: retry_after,
    })
}
