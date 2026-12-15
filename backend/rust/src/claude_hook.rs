use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use omb_backend::harness_mcp::Json;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn run() {
    let budget = std::env::var("OMB_HOOK_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(4_000.0)
        .min(4_000.0);
    let _ = timeout(Duration::from_secs_f64(budget / 1000.0), async {
        let Some(output) = output(Duration::from_secs_f64(
            (budget - 300.0).max(200.0) / 1000.0,
        ))
        .await
        else {
            return;
        };
        let mut stdout = tokio::io::stdout();
        if stdout.write_all(output.as_bytes()).await.is_ok() {
            let _ = stdout.flush().await;
        }
    })
    .await;
}

fn loopback_address(url: &str) -> Option<SocketAddrV4> {
    let authority = url.strip_prefix("http://127.0.0.1")?;
    let port = if authority.is_empty() {
        80
    } else {
        let digits = authority.strip_prefix(':')?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()?
    };
    Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

async fn output(request_budget: Duration) -> Option<String> {
    let address = loopback_address(&std::env::var("OMB_HOOK_URL").ok()?)?;
    let token_file = std::env::var_os("OMB_HOOK_TOKEN_FILE")?;
    let mut bytes = Vec::new();
    tokio::io::stdin()
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > MAX_INPUT_BYTES {
        return None;
    }
    let payload: Json = serde_json::from_slice(&bytes).ok()?;
    let event = payload
        .get("hook_event_name")?
        .as_str()
        .filter(|name| !name.is_empty())?
        .to_owned();

    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options
        .custom_flags((rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW).bits() as i32);
    let file = options.open(token_file).await.ok()?;
    if !file.metadata().await.ok()?.is_file() {
        return None;
    }
    let mut token = String::new();
    file.take((MAX_TOKEN_BYTES + 1) as u64)
        .read_to_string(&mut token)
        .await
        .ok()?;
    if token.len() > MAX_TOKEN_BYTES || token.trim().is_empty() {
        return None;
    }
    let body = Json::Object(vec![
        ("event".into(), Json::String(event.clone())),
        ("payload".into(), payload),
    ]);
    let request = Request::post("/api/internal/hook")
        .header(header::HOST, address.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", token.trim()))
        .body(Body::from(serde_json::to_vec(&body).ok()?))
        .ok()?;
    let reply = timeout(request_budget, exchange(address, request))
        .await
        .ok()??;
    if let Some(data) = reply
        .get("hookSpecificOutput")
        .filter(|value| matches!(value, Json::Object(_) | Json::Array(_)))
    {
        return serde_json::to_string(&Json::Object(vec![(
            "hookSpecificOutput".into(),
            data.clone(),
        )]))
        .ok();
    }
    if matches!(event.as_str(), "SessionStart" | "UserPromptSubmit") {
        return Some(reply.get("context")?.as_str()?.to_owned());
    }
    None
}

async fn exchange(address: SocketAddrV4, request: Request<Body>) -> Option<Json> {
    let socket = TcpStream::connect(address).await.ok()?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await.ok()?;
    tokio::spawn(connection);
    let reply = sender.send_request(request).await.ok()?;
    if !reply.status().is_success() {
        return None;
    }
    let body = to_bytes(Body::new(reply.into_body()), MAX_REPLY_BYTES)
        .await
        .ok()?;
    serde_json::from_slice(&body).ok()
}
