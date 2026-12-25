//! Asking a remote MCP server for its tools over Streamable HTTP, as pinned Node's `probeMcpServer` does
//! (server/mcp-probe.ts, server/mcp-http.ts): initialize, tools/list, end the session. No tool runs.
//!
//! Security invariant: the sign-in goes only to the address given, and nothing a server answers is returned or logged
//! beyond how many tools it named.
use super::integration_http::{ANSWER_MAX, Answer, Call, Failure, send};
use hyper::Method;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: &str = "2025-11-25";
const CLOSE_WITHIN: Duration = Duration::from_secs(2);

/// Why the check failed, as far as a card can act on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    Keys,
    Unreachable,
    NotMcp,
}

/// How MCP servers word a refused key in a JSON-RPC error they answer with HTTP 200.
static UNAUTHORIZED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)unauthori[sz]ed|forbidden|not authenticated|authentication (?:failed|required)|invalid (?:api[ _-]?)?(?:key|token|credentials)")
        .expect("unauthorized pattern")
});

fn event_data(block: &str) -> Option<String> {
    let mut message = true;
    let mut data = Vec::new();
    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => message = value.is_empty() || value == "message",
            "data" => data.push(value),
            _ => {}
        }
    }
    (message && !data.is_empty()).then(|| data.join("\n"))
}

/// The JSON-RPC answer to `id` in a JSON body or an event stream.
fn reply(body: &[u8], stream: bool, id: u64) -> Option<Value> {
    let answers = |text: &str| {
        let parsed: Value = omb_backend::json_input::from_str(text).ok()?;
        let messages = match parsed {
            Value::Array(messages) => messages,
            one => vec![one],
        };
        messages.into_iter().find(|message| {
            message["id"] == id
                && message.get("method").is_none()
                && (message.get("result").is_some() || message.get("error").is_some())
        })
    };
    let text = String::from_utf8_lossy(body);
    if !stream {
        return answers(&text);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.split("\n\n")
        .filter_map(event_data)
        .find_map(|data| answers(&data))
}

struct Session<'a> {
    url: &'a str,
    authorization: &'a str,
    until: Instant,
    id: Option<String>,
    version: Option<String>,
}

impl Session<'_> {
    fn call(&self, method: Method, within: Duration) -> Call<'_> {
        let mut call = Call::new(method, self.url);
        call.within = within;
        call.limit = ANSWER_MAX;
        call.headers = vec![
            ("authorization", self.authorization.to_owned()),
            ("accept", "application/json, text/event-stream".to_owned()),
        ];
        if let Some(id) = &self.id {
            call.headers.push(("mcp-session-id", id.clone()));
        }
        if let Some(version) = &self.version {
            call.headers.push(("mcp-protocol-version", version.clone()));
        }
        call
    }

    async fn post(&mut self, frame: &Value, id: Option<u64>) -> Result<Answer, Refused> {
        let left = self.until.saturating_duration_since(Instant::now());
        let answered = |body: &[u8]| match id {
            Some(id) => reply(body, true, id).is_some(),
            None => true,
        };
        let mut call = self.call(Method::POST, left);
        call.headers
            .push(("content-type", "application/json".to_owned()));
        call.body = frame.to_string().into_bytes();
        call.until = Some(&answered);
        let answer = send(call).await.map_err(|failure| match failure {
            Failure::TooLarge | Failure::Address => Refused::NotMcp,
            _ => Refused::Unreachable,
        })?;
        match answer.status {
            200..=299 => {}
            401 | 403 => return Err(Refused::Keys),
            500.. => return Err(Refused::Unreachable),
            _ => return Err(Refused::NotMcp),
        }
        if let Some(id) = answer.header("mcp-session-id") {
            self.id = Some(id.to_owned());
        }
        Ok(answer)
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value, Refused> {
        let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = self.post(&frame, Some(id)).await?;
        let kind = answer
            .header("content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let stream = kind.starts_with("text/event-stream");
        if !stream && !kind.starts_with("application/json") {
            return Err(Refused::NotMcp);
        }
        let mut message = reply(&answer.body, stream, id).ok_or(Refused::NotMcp)?;
        if let Some(error) = message.get("error") {
            let detail = error["message"].as_str().unwrap_or_default();
            return Err(if UNAUTHORIZED.is_match(detail) {
                Refused::Keys
            } else {
                Refused::NotMcp
            });
        }
        Ok(message["result"].take())
    }

    async fn tools(&mut self) -> Result<usize, Refused> {
        let started = self
            .request(
                1,
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "OpenMausBot", "version": "1" },
                }),
            )
            .await?;
        self.version = started["protocolVersion"].as_str().map(str::to_owned);
        self.post(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            None,
        )
        .await?;
        let listed = self.request(2, "tools/list", json!({})).await?;
        let tools = listed["tools"].as_array().ok_or(Refused::NotMcp)?;
        Ok(tools
            .iter()
            .filter(|tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|name| !omb_backend::js_data::trim(name).is_empty())
            })
            .count())
    }
}

/// How many tools the server at `url` lists for this sign-in.
pub(super) async fn tools(
    url: &str,
    authorization: &str,
    within: Duration,
) -> Result<usize, Refused> {
    let mut session = Session {
        url,
        authorization,
        until: Instant::now() + within,
        id: None,
        version: None,
    };
    let counted = session.tools().await;
    if session.id.is_some() {
        let _ = send(session.call(Method::DELETE, CLOSE_WITHIN)).await;
    }
    counted
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Answers each request with the next reply and keeps what it was sent. `hold` leaves the connection open after
    /// the reply, as a server that keeps its event stream does.
    async fn server(replies: Vec<&'static str>, hold: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        tokio::spawn(async move {
            let mut open = Vec::new();
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 16 * 1024];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                kept.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                socket.write_all(reply.as_bytes()).await.unwrap();
                if hold {
                    open.push(socket);
                }
            }
        });
        (url, seen)
    }

    const STARTED: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nmcp-session-id: s-1\r\nconnection: close\r\ncontent-length: 73\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\",\"a\":1}}\n";
    const NOTED: &str = "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

    #[tokio::test]
    async fn an_event_stream_left_open_still_answers() {
        let listed = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n: hi\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"},{\"name\":\" \"},{\"name\":\"b\"}]}}\n\n";
        let (url, seen) = server(vec![STARTED, NOTED, listed, NOTED], true).await;
        assert_eq!(tools(&url, "Bearer k", Duration::from_secs(5)).await, Ok(2));
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .all(|request| request.contains("authorization: Bearer k"))
        );
        assert!(!seen[0].contains("mcp-session-id"));
        assert!(seen[2].contains("mcp-session-id: s-1"));
        assert!(seen[2].contains("mcp-protocol-version: 2025-06-18"));
        assert!(seen[3].starts_with("DELETE /mcp "));
    }

    #[tokio::test]
    async fn a_refused_key_is_told_from_a_wrong_address() {
        let ask = async |reply: &'static str| {
            let (url, _) = server(vec![reply], false).await;
            tools(&url, "Bearer k", Duration::from_secs(5)).await
        };
        let refused = "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        assert_eq!(ask(refused).await, Err(Refused::Keys));
        let worded = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: 71\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":1,\"message\":\"Invalid API key\"}}";
        assert_eq!(ask(worded).await, Err(Refused::Keys));
        let page = "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\ncontent-length: 2\r\n\r\nhi";
        assert_eq!(ask(page).await, Err(Refused::NotMcp));
        let broken = "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        assert_eq!(ask(broken).await, Err(Refused::Unreachable));
    }
}
