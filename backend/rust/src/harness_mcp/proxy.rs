//! Pinned Node's `server/harness-mcp-proxy.ts` and `harness-mcp-request.ts` for the Data server: the engine's stdio MCP
//! server that only forwards each call, with the turn's capability, to `POST /api/internal/data/mcp`.

use std::io::{self, BufRead, Write};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use tokio::net::TcpStream;

use super::catalog::catalog;

pub const MAX_INPUT_BYTES: usize = 1_048_576;
pub const MAX_OUTPUT_BYTES: usize = 16_777_216;
const TIMEOUT: Duration = Duration::from_millis(130_000);
pub const TOKEN_ENV: &str = "OMB_MCP_TOKEN_DATA";
const NAME: &str = "Data";
const RECOVERY: &str = " The tables already loaded are unchanged; check with data_describe or SHOW TABLES before repeating a load, and do not repeat a statement whose result is uncertain.";

fn failure(id: Value, method: Option<&Value>, message: &str, code: i64) -> Value {
    if method.and_then(Value::as_str) == Some("tools/call") {
        json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": message}], "isError": true}})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
    }
}

enum Unanswered {
    Refused,
    Reset,
    TimedOut,
    Message(String),
}

impl Unanswered {
    fn text(&self) -> String {
        let call = format!("this {} call", NAME.to_lowercase());
        match self {
            Unanswered::Refused => format!(
                "OpenMausBot is restarting, so {call} did not reach it and did not run. Wait a few seconds, then make it again."
            ),
            Unanswered::Reset => format!(
                "OpenMausBot restarted while {call} was running, so it may or may not have taken effect. Check its result before repeating it."
            ),
            Unanswered::TimedOut => format!(
                "OpenMausBot did not answer {call} within {} seconds. It may still be running, or it may already have taken effect. Do not repeat it until its result is checked.",
                TIMEOUT.as_secs()
            ),
            Unanswered::Message(message) => message.clone(),
        }
    }
}

/// The loopback port of `OMB_HARNESS_URL`, as Node accepts it: `http://127.0.0.1|localhost|[::1]:<port>/` and nothing more.
pub(super) fn harness_target(url: &str, token: &str) -> Option<(String, u16)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_owned();
    let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    if token.is_empty()
        || parsed.scheme() != "http"
        || !loopback
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    Some((host, parsed.port_or_known_default()?))
}

async fn post(
    host: &str,
    port: u16,
    token: &str,
    body: String,
) -> Result<(u16, Value), Unanswered> {
    let address = if host == "[::1]" {
        "::1".to_owned()
    } else {
        host.to_owned()
    };
    let socket = TcpStream::connect((address.as_str(), port)).await.map_err(|error| match error.kind() {
        io::ErrorKind::ConnectionRefused => Unanswered::Refused,
        _ => Unanswered::Message(format!("{NAME} connection was interrupted. Do not repeat the action until its state is checked.")),
    })?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| Unanswered::Reset)?;
    tokio::spawn(connection);
    let request = Request::post("/api/internal/data/mcp")
        .header(header::HOST, format!("{host}:{port}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body))
        .map_err(|error| Unanswered::Message(error.to_string()))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Unanswered::Reset)?;
    let status = response.status().as_u16();
    let bytes = to_bytes(Body::new(response.into_body()), MAX_OUTPUT_BYTES)
        .await
        .map_err(|_| Unanswered::Message(format!("{NAME} response exceeded the size limit.")))?;
    let payload = serde_json::from_slice::<Value>(&bytes)
        .map_err(|error| Unanswered::Message(error.to_string()))?;
    Ok((status, payload))
}

/// `capToolListResult`: the first `limit` tools, the rest of the result first as the object spread leaves it.
fn capped(result: Value, limit: Option<usize>) -> Value {
    let (Some(limit), Value::Object(fields)) = (limit, &result) else {
        return result;
    };
    let Some(Value::Array(tools)) = fields.get("tools") else {
        return result;
    };
    let mut out: Map<String, Value> = fields
        .iter()
        .filter(|(key, _)| *key != "tools" && *key != "nextCursor")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.insert(
        "tools".into(),
        Value::Array(tools.iter().take(limit).cloned().collect()),
    );
    Value::Object(out)
}

/// `parseToolLimit`.
fn tool_limit(env: &dyn Fn(&str) -> Option<String>) -> Option<usize> {
    env("OMB_TOOL_LIMIT")
        .filter(|value| {
            (1..=5).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
        })
        .and_then(|value| value.parse().ok())
}

/// One frame's answer; `None` for a notification.
pub async fn request(frame: Value, env: &dyn Fn(&str) -> Option<String>) -> Option<Value> {
    let invalid = || Some(failure(Value::Null, None, "Invalid request.", -32600));
    let Value::Object(message) = &frame else {
        return invalid();
    };
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let method = message.get("method");
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || !method.is_some_and(Value::is_string)
        || !(id.is_null() || id.is_number() || id.is_string())
    {
        return invalid();
    }
    if !message.contains_key("id") {
        return None;
    }
    let method_name = method.and_then(Value::as_str).unwrap_or_default();
    match method_name {
        "initialize" => {
            return Some(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "openmausbot-data", "version": "1"},
                    "instructions": catalog().data.instructions,
                },
            }));
        }
        "ping" => return Some(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
        "tools/list" | "tools/call" => {}
        _ => return Some(failure(id, method, "Method not found.", -32601)),
    }
    let outcome = async {
        let url = env("OMB_HARNESS_URL").unwrap_or_default();
        let token = env(TOKEN_ENV).unwrap_or_default();
        let (host, port) = harness_target(&url, &token).ok_or_else(|| {
            Unanswered::Message(format!("{NAME} connection is not configured. Start a new bot turn from OpenMausBot."))
        })?;
        let body = serde_json::to_string(&json!({"method": method_name, "params": message.get("params").cloned().unwrap_or(json!({}))}))
            .unwrap_or_default();
        if body.len() > MAX_INPUT_BYTES {
            return Err(Unanswered::Message(format!("{NAME} request exceeded the size limit.")));
        }
        let (status, payload) = tokio::time::timeout(TIMEOUT, post(&host, port, &token, body)).await.map_err(|_| Unanswered::TimedOut)??;
        let result = payload.get("result").filter(|_| (200..300).contains(&status));
        let Some(result) = result else {
            return Err(Unanswered::Message(match payload.get("error").and_then(Value::as_str) {
                Some(error) => crate::data::js_slice(error, 2_000),
                None => format!("{NAME} server is unavailable. Start a new bot turn or try again."),
            }));
        };
        Ok(if method_name == "tools/list" { capped(result.clone(), tool_limit(env)) } else { result.clone() })
    }
    .await;
    Some(match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(unanswered) => failure(
            id,
            method,
            &format!("{}{RECOVERY}", unanswered.text()),
            -32603,
        ),
    })
}

/// Serves the stdio session: newline-delimited JSON-RPC 2.0, answers in order.
pub fn serve(
    env: &dyn Fn(&str) -> Option<String>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    if env("OMB_TOOL_SCHEMA_PROFILE").is_some_and(|profile| !profile.is_empty()) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the Rust data server does not support OMB_TOOL_SCHEMA_PROFILE",
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read =
            io::Read::take(&mut input, MAX_INPUT_BYTES as u64 + 1).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_INPUT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP frame exceeded the size limit",
            ));
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&text) {
            Ok(frame) => runtime.block_on(request(frame, env)),
            Err(_) => Some(failure(Value::Null, None, "Parse error.", -32700)),
        };
        if let Some(answer) = answer {
            let mut encoded = serde_json::to_string(&answer)?;
            encoded.push('\n');
            if encoded.len() > MAX_OUTPUT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP answer exceeded the size limit",
                ));
            }
            output.write_all(encoded.as_bytes())?;
            output.flush()?;
        }
    }
}

#[cfg(all(test, feature = "data"))]
mod tests {
    use super::*;
    use crate::harness_mcp::{Harness, Kind, router};
    use std::sync::Arc;

    #[tokio::test]
    async fn the_stdio_server_forwards_each_call_with_the_turns_capability() {
        let dir = tempfile::tempdir().unwrap();
        let data = Arc::new(crate::data::tools::DataService::new(
            dir.path().to_owned(),
            |_| None,
        ));
        let harness = Arc::new(Harness::new(|id| id == "bot").with_data(data));
        let generation = harness.capabilities.begin_turn("thread");
        let token = harness
            .capabilities
            .mint("bot", "thread", &generation, Kind::Data)
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(axum::serve(listener, router(harness.clone())).into_future());
        let url = format!("http://127.0.0.1:{port}/");
        let env = |name: &str| match name {
            "OMB_HARNESS_URL" => Some(url.clone()),
            TOKEN_ENV => Some(token.clone()),
            _ => None,
        };

        let init = request(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            &env,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "openmausbot-data");
        assert_eq!(
            init["result"]["instructions"],
            json!(catalog().data.instructions)
        );
        let listed = request(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &env,
        )
        .await
        .unwrap();
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            names,
            [
                "data_load",
                "data_describe",
                "data_sql",
                "data_show",
                "data_export"
            ]
        );
        let called = request(
            json!({"jsonrpc": "2.0", "id": "x", "method": "tools/call", "params": {"name": "data_sql", "arguments": {"sql": "SELECT 41 + 1 AS n"}}}),
            &env,
        )
        .await
        .unwrap();
        assert_eq!(called["id"], "x");
        assert_eq!(called["result"]["structuredContent"]["rows"], json!([[42]]));
        assert_eq!(
            called["result"]["structuredContent"]["table"],
            "omb_results.q_1"
        );
        assert!(
            request(
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                &env
            )
            .await
            .is_none()
        );

        // The revoked turn's call is an error result the model reads, with the recovery advice.
        harness.capabilities.end_turn("thread", &generation);
        let refused = request(
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "data_describe", "arguments": {}}}),
            &env,
        )
        .await
        .unwrap();
        assert_eq!(refused["result"]["isError"], true);
        assert!(
            refused["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with(RECOVERY)
        );

        let elsewhere = |name: &str| match name {
            "OMB_HARNESS_URL" => Some("http://example.com/".to_owned()),
            TOKEN_ENV => Some("t".to_owned()),
            _ => None,
        };
        let unset = request(
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
            &elsewhere,
        )
        .await
        .unwrap();
        assert_eq!(
            unset["error"]["message"],
            format!(
                "Data connection is not configured. Start a new bot turn from OpenMausBot.{RECOVERY}"
            )
        );
        assert_eq!(
            request(json!([1]), &env).await.unwrap()["error"]["code"],
            -32600
        );
    }
}
