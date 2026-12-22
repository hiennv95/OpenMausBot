//! The agents tools that read through the backend's `/api/internal/` routes: pinned Node's `agents-call.ts` and
//! `agents-client.ts` for the tools this backend has ported.

use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;

use crate::engine::prompt::peer_name;

use super::json::Json;
use super::tool_results::{MAX_UNITS, PREVIEW_UNITS, prefix};

use super::proxy::harness_target;

const MAX_RESPONSE_BYTES: usize = 16_777_216;
const TIMEOUT: Duration = Duration::from_secs(130);
const LARGE_RESULT_CHARS: usize = 24_000;

/// What the tool answers: its text, and whether it is an error.
pub type Answer = (String, bool);

/// `None` when this backend has not ported the tool.
pub fn call(name: &str, arguments: &Json, env: &dyn Fn(&str) -> Option<String>) -> Option<Answer> {
    if !matches!(name, "list_bots" | "tool_result_read") {
        return None;
    }
    if let Some(problem) = super::bounds::out_of_bounds(name, arguments) {
        return Some((problem, true));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    Some(runtime.block_on(async {
        if name == "tool_result_read" {
            return match read_result(arguments, env).await {
                Ok(answer) => answer,
                Err(message) => (bounded(&message, env).await, true),
            };
        }
        match list_bots(env).await {
            Ok(text) => (bounded(&text, env).await, false),
            Err(message) => (bounded(&message, env).await, true),
        }
    }))
}

async fn read_result(
    arguments: &Json,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Answer, String> {
    let offset = match arguments.get("offset") {
        None => Some(0),
        Some(Json::Number(number)) => number
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= 9_007_199_254_740_991.0)
            .map(|n| n as u64),
        Some(_) => None,
    };
    let id = arguments.get("id").and_then(Json::as_str).filter(|id| {
        id.len() == 38
            && id.starts_with("r-")
            && id[2..]
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    });
    let (Some(id), Some(offset)) = (id, offset) else {
        return Ok((
            "Use the saved result id and a non-negative integer offset from its notice.".to_owned(),
            true,
        ));
    };
    let page = api(
        env,
        "GET",
        &format!(
            "/api/internal/tool-result?id={}&offset={offset}",
            encode(id)
        ),
        None,
    )
    .await?;
    let field = |key: &str| page.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
    let tail = if field("nextOffset") < field("length") {
        format!(
            "Read more with tool_result_read id \"{id}\" and offset {}.",
            js_string(page.get("nextOffset"))
        )
    } else if truthy(page.get("truncated")) {
        "End of retained result. The original tail exceeded the storage limit and was omitted."
            .to_owned()
    } else {
        "End of retained result.".to_owned()
    };
    let text = match page.get("text") {
        None | Some(Value::Null) => String::new(),
        other => js_string(other),
    };
    Ok((format!("{text}\n\n[{tail}]"), false))
}

async fn list_bots(env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let bot = env("OMB_BOT_ID").unwrap_or_default();
    let path = format!("/api/internal/agents?self={}", encode(&bot));
    let answer = api(env, "GET", &path, None).await?;
    let bots = answer
        .get("bots")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let elsewhere = match answer.get("elsewhere").and_then(Value::as_str) {
        Some(line) if !line.is_empty() => format!("\n\n{line}"),
        _ => String::new(),
    };
    if bots.is_empty() {
        return Ok(format!("No other bots you can reach yet.{elsewhere}"));
    }
    let lines: Vec<String> = bots.iter().map(line).collect();
    Ok(format!(
        "Bots you can reach (every department; you can contact any of them):\n{}\n\nUse coordinate_bots for concrete work or, with consult: true, for advice, then end your turn. Busy teammates queue and results resume you automatically.{elsewhere}",
        lines.join("\n")
    ))
}

fn line(bot: &Value) -> String {
    let text = |key: &str| js_string(bot.get(key));
    let role = if truthy(bot.get("title")) {
        format!(" — {}", text("title"))
    } else {
        String::new()
    };
    let about = if truthy(bot.get("description")) {
        format!(" ({})", crate::data::js_slice(&text("description"), 120))
    } else {
        String::new()
    };
    let state = match bot.get("statusText").and_then(Value::as_str) {
        Some(words) if bot.get("status").and_then(Value::as_str) != Some("available") => words,
        Some(_) => "",
        None if truthy(bot.get("busy")) => "busy",
        None => "",
    };
    let team = match bot.get("section").and_then(Value::as_str) {
        Some(section) => {
            let name = peer_name(section);
            format!(
                ", department: {}",
                if name.is_empty() { "General" } else { &name }
            )
        }
        None => String::new(),
    };
    let state = if state.is_empty() {
        String::new()
    } else {
        format!(", {state}")
    };
    format!(
        "- {}{role}{about} [id: {}, model: {}{team}{state}]",
        text("name"),
        text("id"),
        text("model")
    )
}

/// JavaScript truthiness for a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `String(value)`, for a field a template literal reads.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `harnessClientFromEnv().api(path, init)`: the route's JSON object, or the route's `error` sentence.
async fn api(
    env: &dyn Fn(&str) -> Option<String>,
    method: &str,
    path: &str,
    body: Option<String>,
) -> Result<Value, String> {
    let url = env("OMB_HARNESS_URL").unwrap_or_default();
    let token = env("OMB_COMMS_TOKEN").unwrap_or_default();
    let (host, port) = harness_target(&url, &token).ok_or_else(|| {
        "The OpenMausBot connection is not configured. Start a new bot turn from OpenMausBot."
            .to_owned()
    })?;
    let unreachable = || {
        "OpenMausBot did not answer this call, so it did not run. Try again, or start a new bot turn.".to_owned()
    };
    let exchange = async {
        let address = if host == "[::1]" {
            "::1"
        } else {
            host.as_str()
        };
        let socket = TcpStream::connect((address, port))
            .await
            .map_err(|_| unreachable())?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| unreachable())?;
        tokio::spawn(connection);
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, format!("{host}:{port}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body.map_or_else(Body::empty, Body::from))
            .map_err(|error| error.to_string())?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| unreachable())?;
        let status = response.status().as_u16();
        let bytes = to_bytes(Body::new(response.into_body()), MAX_RESPONSE_BYTES)
            .await
            .map_err(|_| "The OpenMausBot answer exceeded the size limit.".to_owned())?;
        Ok::<_, String>((status, bytes))
    };
    let (status, bytes) = tokio::time::timeout(TIMEOUT, exchange)
        .await
        .map_err(|_| unreachable())??;
    let body = crate::json_input::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object);
    if !(200..300).contains(&status) {
        return Err(body
            .as_ref()
            .and_then(|body| body.get("error"))
            .map_or_else(|| format!("HTTP {status}"), |error| js_string(Some(error))));
    }
    body.ok_or_else(|| format!("Harness returned an invalid JSON object (HTTP {status})."))
}

/// `boundedAgentResult`: a long result is cut to its preview and the redacted rest is saved for `tool_result_read`.
async fn bounded(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    if text.encode_utf16().count() <= LARGE_RESULT_CHARS {
        return text.to_owned();
    }
    let redacted: Vec<u16> = crate::template_privacy::redact_credentials(text, &[])
        .encode_utf16()
        .collect();
    let preview = prefix(&redacted, PREVIEW_UNITS);
    let retained = prefix(&redacted, MAX_UNITS);
    let truncated = retained.len() < redacted.len();
    let shown = String::from_utf16_lossy(preview);
    let body =
        serde_json::json!({"text": String::from_utf16_lossy(retained), "truncated": truncated})
            .to_string();
    let saved = api(env, "POST", "/api/internal/tool-result", Some(body))
        .await
        .ok()
        .and_then(|saved| {
            let id = saved.get("id")?.as_str()?.to_owned();
            let valid = id.len() == 38
                && id.starts_with("r-")
                && id[2..]
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'));
            valid.then(|| (id, truncated || truthy(saved.get("truncated"))))
        });
    let units = preview.len();
    match saved {
        Some((id, cut)) => format!(
            "{shown}\n\n[Large tool result: showing the first {units} characters. {} If a missing detail is needed, call tool_result_read with id \"{id}\" and offset {units}. Saved results expire after one hour, on app restart, or under cache pressure. Do not repeat an action just to retrieve its output.]",
            if cut {
                "Only a bounded portion was retained; the remaining tail was omitted."
            } else {
                "The remaining redacted result is temporarily saved."
            }
        ),
        None => format!(
            "{shown}\n\n[Large tool result: showing the first {units} characters. The remaining output could not be saved. The original operation was not retried. Do not repeat an action just to retrieve its output.]"
        ),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_line_follows_the_pinned_template() {
        let bot = json!({"id": "i", "name": "N", "model": "m", "section": "", "status": "working",
            "statusText": "working right now", "title": "T", "description": "D"});
        assert_eq!(
            line(&bot),
            "- N — T (D) [id: i, model: m, department: General, working right now]"
        );
        let plain = json!({"id": "i", "name": "N", "model": "m", "status": "available", "statusText": "available", "busy": false});
        assert_eq!(line(&plain), "- N [id: i, model: m]");
        let old = json!({"id": "i", "name": "N", "busy": true});
        assert_eq!(line(&old), "- N [id: i, model: undefined, busy]");
    }

    #[tokio::test]
    async fn a_long_result_that_cannot_be_saved_keeps_its_first_sixteen_thousand_units_and_says_so()
    {
        let nowhere = |_: &str| None;
        let cut = bounded(&"a".repeat(24_001), &nowhere).await;
        assert!(cut.starts_with(&"a".repeat(16_000)));
        assert!(cut.contains(
            "showing the first 16000 characters. The remaining output could not be saved"
        ));
        assert_eq!(bounded("short", &nowhere).await, "short");
    }
}
