use super::admin_caller::admitted;
use super::{CompanionRead, folder};
use crate::desktop::Desktop;
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use omb_backend::workspace_lease::WorkspaceLease;
use omb_backend::x_connector::{Using, parse_included_usage, status};
use serde_json::Value;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

const USAGE_FRESH: Duration = Duration::from_secs(30);
const USAGE_WITHIN: Duration = Duration::from_secs(10);
const USAGE_MAX: usize = 2 * 1024 * 1024;
const MAX_CONFIG: usize = 16 * 1024 * 1024;

/// The plan's relay credential. On this backend only a test stand-in on this computer (`OMB_CLOUD_X_URL` an
/// `http://127.0.0.1:<port>` origin, with `OMB_CLOUD_X_TOKEN`); a signed-in desktop's
/// parent-port access is not read. Security: the token goes only to that origin and never into an answer or a log.
struct Relay {
    port: u16,
    host: String,
    token: Zeroizing<String>,
}

impl Relay {
    fn from_env() -> Option<Self> {
        Self::parse(
            std::env::var("OMB_CLOUD_X_URL").ok().as_deref(),
            std::env::var("OMB_CLOUD_X_TOKEN").ok().as_deref(),
        )
    }

    fn parse(url: Option<&str>, token: Option<&str>) -> Option<Self> {
        let token = Zeroizing::new(omb_backend::js_data::trim(token?).to_owned());
        let origin = omb_backend::js_data::trim(url?).trim_end_matches('/');
        let port = origin.strip_prefix("http://127.0.0.1:")?;
        if port.starts_with('0') {
            return None;
        }
        let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
        (!token.is_empty()).then(|| Self {
            port,
            host: format!("127.0.0.1:{port}"),
            token,
        })
    }
}

struct Cached {
    at: Instant,
    usage: Option<Value>,
}

#[derive(Clone)]
struct XRoutes {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
    relay: Arc<Option<Relay>>,
    cached: Arc<Mutex<Option<Cached>>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/x/status", any(serve))
        .with_state(XRoutes {
            desktop,
            lease,
            relay: Arc::new(Relay::from_env()),
            cached: Arc::default(),
        })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// `researchCredential(cfg.treg?.key)`'s own half: `OMB_TREG_KEY` when set, else the saved key, trimmed.
fn own_key(lease: &WorkspaceLease) -> io::Result<bool> {
    if let Ok(key) = std::env::var("OMB_TREG_KEY") {
        return Ok(!omb_backend::js_data::trim(&key).is_empty());
    }
    lease.ensure_current()?;
    let config = match folder::read(&lease.open_root()?, "config.json", MAX_CONFIG) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            omb_backend::json_input::from_slice::<Value>(bytes).unwrap_or(Value::Null)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error),
    };
    Ok(config["treg"]["key"]
        .as_str()
        .is_some_and(|key| !omb_backend::js_data::trim(key).is_empty()))
}

/// `readIncludedXUsage`: `GET <relay>/usage`, or None for any failure, redirect, oversized or other-shaped answer.
async fn read_usage(relay: &Relay) -> Option<Value> {
    let exchange = async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, relay.port))
            .await
            .ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
        let request = hyper::Request::get("/usage")
            .header("host", relay.host.as_str())
            .header("authorization", format!("Bearer {}", relay.token.as_str()))
            .header("accept", "application/json")
            .header("connection", "close")
            .body(Body::empty())
            .ok()?;
        let reading = async {
            let response = sender.send_request(request).await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let bytes = to_bytes(Body::new(response.into_body()), USAGE_MAX)
                .await
                .ok()?;
            let value = omb_backend::json_input::from_slice::<Value>(&bytes).ok()?;
            parse_included_usage(&value)
        };
        tokio::pin!(connection);
        tokio::pin!(reading);
        tokio::select! {
            biased;
            usage = &mut reading => usage,
            _ = &mut connection => reading.await,
        }
    };
    tokio::time::timeout(USAGE_WITHIN, exchange)
        .await
        .ok()
        .flatten()
}

async fn serve(
    State(routes): State<XRoutes>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    companion: Option<Extension<CompanionRead>>,
) -> Response {
    let caller = match admitted(&routes.desktop, &headers, &companion, &method) {
        Ok(caller) => caller,
        Err(refusal) => return *refusal,
    };
    let answered = handle(&routes, method, query).await;
    caller.respond(answered)
}

async fn handle(routes: &XRoutes, method: Method, query: Option<String>) -> Response {
    if method != Method::GET {
        return answer(
            StatusCode::METHOD_NOT_ALLOWED,
            serde_json::json!({ "error": "Use GET." }),
        );
    }
    let own = {
        let lease = routes.lease.lock().await;
        match own_key(&lease) {
            Ok(own) => own,
            Err(_) => {
                return answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    serde_json::json!({ "error": "Settings could not be read" }),
                );
            }
        }
    };
    let relay = routes.relay.as_ref().as_ref();
    let using = if own {
        Some(Using::Own)
    } else {
        relay.map(|_| Using::Included)
    };
    let refresh = url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .find(|(key, _)| key == "refresh")
        .is_some_and(|(_, value)| value == "1");
    let usage = match relay {
        None => None,
        Some(relay) => {
            let mut cached = routes.cached.lock().await;
            match cached.as_ref() {
                Some(held) if !refresh && held.at.elapsed() < USAGE_FRESH => held.usage.clone(),
                _ => {
                    let usage = read_usage(relay).await;
                    *cached = Some(Cached {
                        at: Instant::now(),
                        usage: usage.clone(),
                    });
                    usage
                }
            }
        }
    };
    answer(StatusCode::OK, status(using, relay.is_some(), usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_origin_on_127_0_0_1_is_a_relay() {
        let relay =
            |url: &str| Relay::parse(Some(url), Some(" fake-relay-token ")).map(|relay| relay.host);
        assert_eq!(
            relay("http://127.0.0.1:4100").as_deref(),
            Some("127.0.0.1:4100")
        );
        assert_eq!(
            relay("http://127.0.0.1:4100/").as_deref(),
            Some("127.0.0.1:4100")
        );
        assert_eq!(relay("http://localhost:4100/"), None);
        assert_eq!(relay("http://[::1]:4100"), None);
        assert_eq!(relay("http://127.0.0.1:4100/relay"), None);
        assert_eq!(relay("https://relay.example"), None);
        assert_eq!(relay("http://127.0.0.1:0"), None);
        assert_eq!(relay("http://127.0.0.1:04100"), None);
        assert!(Relay::parse(Some("http://127.0.0.1:4100"), Some("  ")).is_none());
        assert!(Relay::parse(Some("http://127.0.0.1:4100"), None).is_none());
    }
}
