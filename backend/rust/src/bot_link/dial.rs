//! The requests this place makes to a place it asks (pinned Node server/bot-link/dial.ts): who answers at its address, and
//! one exchange. Plain http only: this build has no TLS, so an https address is never dialled.
//!
//! Security invariant: the sign-in goes in one header of the one request to the address the owner named, never into a
//! log, an error or an answer. A redirect is an error, as Node's `redirect: "error"`. Every request is bounded in time and
//! every answer in size.
use super::units;
use crate::json_input;
use axum::body::{Body, to_bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::time::Duration;
use tokio::net::TcpStream;
use url::Url;

pub const LEVEL_HEADER: &str = "x-omb-bot-link";
pub const PROTOCOL_LEVEL: u8 = 3;
pub const HOLD_MS: u64 = 25_000;
const BACKGROUND_HEADER: &str = "x-omb-background";
const IDENTITY_PATH: &str = "/.well-known/openmausbot/environment";
const SYNC_PATH: &str = "/api/bot-link/sync";
const IDENTITY_MAX: usize = 64 * 1024;
pub const ANSWER_MAX: usize = 4 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(10);
const IDENTITY_WITHIN: Duration = Duration::from_secs(10);

/// What a place said it reads, or 1.
pub fn level_of(header: Option<&str>) -> u8 {
    match header.and_then(|value| value.trim().parse::<f64>().ok()) {
        Some(said) if said.fract() == 0.0 && said >= 1.0 => {
            said.min(f64::from(PROTOCOL_LEVEL)) as u8
        }
        _ => 1,
    }
}

struct Reply {
    status: u16,
    level: Option<String>,
    body: Result<axum::body::Bytes, ()>,
}

fn target(origin: &str) -> Result<(String, u16, String), String> {
    let url = Url::parse(origin).map_err(|_| "the address is not one".to_owned())?;
    if url.scheme() != "http" {
        return Err("this server connects only over plain http".into());
    }
    let host = url.host_str().ok_or("the address has no host")?.to_owned();
    let port = url.port().unwrap_or(80);
    let header = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    Ok((host.trim_matches(['[', ']']).to_owned(), port, header))
}

async fn call(
    origin: &str,
    request: hyper::http::request::Builder,
    body: Vec<u8>,
    limit: usize,
    within: Duration,
) -> Result<Reply, String> {
    let (host, port, header) = target(origin)?;
    let exchange = async {
        let stream = tokio::time::timeout(CONNECT, TcpStream::connect((host.as_str(), port)))
            .await
            .map_err(|_| "it did not answer".to_owned())?
            .map_err(|_| "it could not be reached".to_owned())?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| "it did not answer".to_owned())?;
        let request = request
            .header("host", header)
            .header("connection", "close")
            .body(Body::from(body))
            .map_err(|_| "the request could not be made".to_owned())?;
        let reading = async {
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| "it did not answer".to_owned())?;
            let status = response.status().as_u16();
            let level = response
                .headers()
                .get(LEVEL_HEADER)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body = if (200..300).contains(&status) {
                to_bytes(Body::new(response.into_body()), limit)
                    .await
                    .map_err(|_| ())
            } else {
                Ok(axum::body::Bytes::new())
            };
            Ok::<_, String>(Reply {
                status,
                level,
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
    };
    tokio::time::timeout(within, exchange)
        .await
        .map_err(|_| "it did not answer in time".to_owned())?
}

/// Who answers at `origin`, by its own word and with no sign-in.
pub async fn identity(origin: &str) -> Result<String, String> {
    let request = hyper::Request::get(IDENTITY_PATH)
        .header("accept", "application/json")
        .header("cache-control", "no-cache")
        .header("pragma", "no-cache");
    let reply = call(origin, request, Vec::new(), IDENTITY_MAX, IDENTITY_WITHIN).await?;
    let said = (200..300)
        .contains(&reply.status)
        .then(|| reply.body.ok())
        .flatten()
        .and_then(|body| json_input::from_slice::<Value>(&body).ok())
        .and_then(|body| body.get("environmentId")?.as_str().map(str::to_owned))
        .filter(|id| !id.is_empty());
    said.ok_or_else(|| "the other place did not say who it is".to_owned())
}

pub struct Answer {
    pub session: String,
    pub frames: Vec<(u64, Value)>,
}

/// The answer to one exchange (Node's `syncAnswer`): `{ session, frames: [{ seq, frame }] }`, strict.
pub fn answer(bytes: &[u8]) -> Option<Answer> {
    let Value::Object(body) = json_input::from_slice::<Value>(bytes).ok()? else {
        return None;
    };
    if body.len() != 2 {
        return None;
    }
    let session = body.get("session")?.as_str()?;
    if !(1..=80).contains(&units(session)) {
        return None;
    }
    let frames = body
        .get("frames")?
        .as_array()
        .filter(|frames| frames.len() <= 2_000)?;
    let mut numbered = Vec::new();
    for entry in frames {
        let entry = entry.as_object()?;
        if !entry.keys().all(|key| key == "seq" || key == "frame") {
            return None;
        }
        let seq = entry.get("seq")?.as_f64()?;
        if seq < 1.0 || seq.fract() != 0.0 || seq > 9_007_199_254_740_991.0 {
            return None;
        }
        numbered.push((
            seq as u64,
            entry.get("frame").cloned().unwrap_or(Value::Null),
        ));
    }
    Some(Answer {
        session: session.to_owned(),
        frames: numbered,
    })
}

pub enum Synced {
    Answer {
        answer: Answer,
        level: u8,
    },
    /// 401 or 403: the sign-in is no longer one the other place knows.
    NeedsPairing,
}

/// One exchange: `body` is `{ fresh, ack, frames, wait }`; the other place may hold it for `hold_ms`.
pub async fn sync(
    origin: &str,
    token: &str,
    body: &Value,
    hold_ms: u64,
    foreground: bool,
) -> Result<Synced, String> {
    let mut request = hyper::Request::post(SYNC_PATH)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("cache-control", "no-cache")
        .header("pragma", "no-cache")
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin)
        .header(LEVEL_HEADER, PROTOCOL_LEVEL.to_string());
    if !foreground {
        request = request.header(BACKGROUND_HEADER, "1");
    }
    let body = serde_json::to_vec(body).map_err(|_| "the request could not be made".to_owned())?;
    let within = Duration::from_millis(hold_ms + 15_000);
    let reply = call(origin, request, body, ANSWER_MAX, within).await?;
    if reply.status == 401 || reply.status == 403 {
        return Ok(Synced::NeedsPairing);
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("the other place answered {}", reply.status));
    }
    let bytes = reply
        .body
        .map_err(|()| "its answer was too large or broke off".to_owned())?;
    let answer = answer(&bytes).ok_or("the other place's answer did not parse")?;
    Ok(Synced::Answer {
        answer,
        level: level_of(reply.level.as_deref()),
    })
}

/// One request that says a link is over. True when the place took it or no longer knows the link.
pub async fn bye(origin: &str, token: &str) -> bool {
    let request = hyper::Request::post(SYNC_PATH)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .header("origin", origin)
        .header(BACKGROUND_HEADER, "1");
    let body = br#"{"ack":0,"frames":[{"t":"bye"}],"wait":0}"#.to_vec();
    call(origin, request, body, ANSWER_MAX, Duration::from_secs(5))
        .await
        .is_ok_and(|reply| {
            (200..300).contains(&reply.status) || reply.status == 401 || reply.status == 403
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_is_strict_and_the_address_is_plain_http() {
        let good = json!({"session": "s", "frames": [{"seq": 1, "frame": {"t": "bye"}}]});
        assert!(answer(good.to_string().as_bytes()).is_some());
        for bad in [
            json!({"session": "", "frames": []}),
            json!({"session": "s", "frames": [{"seq": 0, "frame": null}]}),
            json!({"session": "s", "frames": [{"seq": 1.5, "frame": null}]}),
            json!({"session": "s", "frames": [{"seq": 1, "frame": null, "more": 1}]}),
            json!({"session": "s", "frames": [], "more": 1}),
            json!({"session": 1, "frames": []}),
        ] {
            assert!(answer(bad.to_string().as_bytes()).is_none(), "{bad}");
        }
        assert!(answer(b"[]").is_none());
        assert!(target("https://x.test").is_err());
        assert_eq!(target("http://[::1]:9").unwrap().0, "::1");
        assert_eq!(level_of(Some("7")), 3);
        assert_eq!(level_of(Some("x")), 1);
    }
}
