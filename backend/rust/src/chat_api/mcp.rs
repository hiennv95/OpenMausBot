//! A stdio MCP client for one server of one turn. Pinned Node: `ChatMcpClient` in `chat-mcp-tools.ts`.
use super::preview::redact_text;
use super::text::slice_utf16;
use crate::codex::Stdio as Server;
use crate::engine::claude_invocation::Entries;
use crate::engine::probe_process::ProbeProcess;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::mpsc,
    time::Instant,
};

const STARTUP_TIMED_OUT: &str = "MCP startup timed out";
pub(super) const REQUEST_TIMED_OUT: &str =
    "MCP request timed out; execution outcome may be uncertain";
const CANNOT_START: &str = "MCP server could not start; check its command and installation";
const STDERR_TAIL: usize = 4_000;
const MAX_PAGES: usize = 100;
const MAX_FRAMES: usize = 10_000;
const SERVER_TOOLS_MAX: usize = 2_000;

#[derive(Debug, PartialEq)]
pub(super) struct Failed {
    /// The server answered with an error, so it is still usable.
    pub refused: bool,
    pub message: String,
}

fn failed(message: impl Into<String>) -> Failed {
    Failed {
        refused: false,
        message: message.into(),
    }
}

pub(super) struct Client {
    process: Option<ProbeProcess>,
    stdin: Option<ChildStdin>,
    frames: mpsc::Receiver<Result<Value, &'static str>>,
    stderr: Arc<Mutex<String>>,
    /// The server's configured values, masked wherever its own words are shown.
    configured: Vec<String>,
    frame_bytes: usize,
    next_id: u64,
    failure: Option<String>,
}

impl Client {
    /// `env` already holds neither workspace nor provider credentials; the server's own entries go on top.
    pub fn spawn(
        server: &Server,
        env: &Entries<String>,
        frame_bytes: usize,
    ) -> Result<Self, String> {
        let mut env = env.clone();
        for (key, value) in &server.env {
            env.set(key, value.clone());
        }
        let mut command = Command::new(&server.command);
        command
            .args(&server.args)
            .env_clear()
            .envs(env.iter())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = ProbeProcess::spawn(&mut command).map_err(|_| CANNOT_START.to_owned())?;
        let stdin = process.take_stdin();
        let (Some(mut stdout), Some(mut errors)) = (process.take_stdout(), process.take_stderr())
        else {
            return Err(CANNOT_START.into());
        };
        let (tx, frames) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut buffer: Vec<u8> = Vec::new();
            let mut chunk = vec![0; 64 * 1024];
            let mut count = 0;
            loop {
                let read = match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => read,
                };
                let scanned = buffer.len();
                buffer.extend_from_slice(&chunk[..read]);
                let mut start = 0;
                let mut from = scanned;
                while let Some(at) = buffer[from..].iter().position(|byte| *byte == b'\n') {
                    let end = from + at;
                    count += 1;
                    let frame = if count > MAX_FRAMES {
                        Err("MCP session exceeded the response frame count limit")
                    } else if end - start > frame_bytes {
                        Err("MCP response exceeds the frame limit")
                    } else {
                        let line = String::from_utf8_lossy(&buffer[start..end]);
                        start = end + 1;
                        from = start;
                        if line.trim().is_empty() {
                            continue;
                        }
                        crate::json_input::from_str::<Value>(&line)
                            .map_err(|_| "MCP server returned invalid JSON")
                    };
                    let bad = frame.is_err();
                    if tx.send(frame).await.is_err() || bad {
                        return;
                    }
                }
                buffer.drain(..start);
                if buffer.len() > frame_bytes {
                    let _ = tx.send(Err("MCP response exceeds the frame limit")).await;
                    return;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = stderr.clone();
        tokio::spawn(async move {
            let mut chunk = vec![0; 4096];
            while let Ok(read @ 1..) = errors.read(&mut chunk).await {
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                tail.push_str(&String::from_utf8_lossy(&chunk[..read]));
                if tail.len() > STDERR_TAIL {
                    let mut cut = tail.len() - STDERR_TAIL;
                    while !tail.is_char_boundary(cut) {
                        cut += 1;
                    }
                    tail.drain(..cut);
                }
            }
        });
        Ok(Self {
            process: Some(process),
            stdin,
            frames,
            stderr,
            configured: server
                .env
                .iter()
                .filter(|(_, value)| value.len() >= 6)
                .map(|(_, value)| value.clone())
                .collect(),
            frame_bytes,
            next_id: 1,
            failure: None,
        })
    }

    pub async fn close(&mut self) {
        self.stdin = None;
        self.failure
            .get_or_insert_with(|| "MCP session closed".into());
        if let Some(process) = self.process.take() {
            let _ = process.finish().await;
        }
    }

    /// The last line the server wrote to stderr, masked before it is cut.
    fn last_words(&self) -> String {
        let tail = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let whole = if tail.len() >= STDERR_TAIL - 4 {
            tail.split_once('\n').map_or("", |(_, rest)| rest)
        } else {
            tail.as_str()
        };
        let mut masked = whole.to_owned();
        for value in &self.configured {
            masked = masked.replace(value, "[redacted]");
        }
        redact_text(&masked)
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .map(|line| format!(" It last said: {}", slice_utf16(line, 300)))
            .unwrap_or_default()
    }

    async fn write(&mut self, frame: &Value) -> Result<(), Failed> {
        let mut line = frame.to_string();
        line.push('\n');
        if line.len() > self.frame_bytes {
            return Err(failed("MCP request exceeds the frame limit"));
        }
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| failed("MCP session closed"))?;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|_| failed("MCP server input closed"))
    }

    async fn exchange(&mut self, id: u64, method: &str, params: Value) -> Result<Value, Failed> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        loop {
            let message = match self.frames.recv().await {
                Some(Ok(message)) => message,
                Some(Err(why)) => return Err(failed(why)),
                None => {
                    // What it said on the way out is read before it is quoted.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return Err(failed(format!(
                        "MCP server exited before the session closed.{}",
                        self.last_words()
                    )));
                }
            };
            if message["jsonrpc"] != "2.0" {
                return Err(failed("MCP server returned an invalid RPC envelope"));
            }
            if message["method"].is_string() {
                if message["id"].is_number() || message["id"].is_string() {
                    self.write(&json!({"jsonrpc": "2.0", "id": message["id"],
                        "error": {"code": -32601, "message": "Client method not supported"}}))
                        .await?;
                }
                continue;
            }
            let Some(answered) = message["id"].as_f64() else {
                return Err(failed("MCP server returned an invalid response ID"));
            };
            if answered != id as f64 {
                continue;
            }
            if let Some(error) = message.get("error") {
                // The server's own message may hold anything, so only its code is kept.
                let code = error["code"]
                    .as_i64()
                    .map_or_else(|| "?".to_owned(), |code| code.to_string());
                return Err(Failed {
                    refused: true,
                    message: format!(
                        "MCP request failed; inspect the configured integration (method {method}, JSON-RPC code {code})"
                    ),
                });
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| failed("MCP response has no result"));
        }
    }

    /// One request. A failure closes the server, except a refusal or a read-only call's timeout when asked for.
    pub async fn call(
        &mut self,
        method: &str,
        params: Value,
        within: Duration,
        keep_refused: bool,
        keep_timeout: bool,
        startup: bool,
    ) -> Result<Value, Failed> {
        let timed_out = if startup {
            STARTUP_TIMED_OUT
        } else {
            REQUEST_TIMED_OUT
        };
        if let Some(why) = &self.failure {
            return Err(failed(why.clone()));
        }
        let id = self.next_id;
        self.next_id += 1;
        let result = if within.is_zero() {
            Err(failed(timed_out))
        } else {
            match tokio::time::timeout(within, self.exchange(id, method, params)).await {
                Ok(result) => result,
                Err(_) => {
                    if method != "initialize" {
                        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                            "params": {"requestId": id, "reason": "Cancelled"}});
                        let _ =
                            tokio::time::timeout(Duration::from_secs(1), self.write(&cancel)).await;
                    }
                    Err(failed(timed_out))
                }
            }
        };
        if let Err(error) = &result {
            let kept = (error.refused && keep_refused)
                || (keep_timeout && error.message == REQUEST_TIMED_OUT);
            if !kept {
                let why = error.message.clone();
                self.close().await;
                self.failure = Some(why);
            }
        }
        result
    }

    /// The handshake and every page of the tool list, within one startup budget.
    pub async fn tools(&mut self, startup: Duration) -> Result<Vec<Value>, String> {
        let deadline = Instant::now() + startup;
        let left = |deadline: Instant| deadline.saturating_duration_since(Instant::now());
        let handshake = json!({"protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "openmausbot-chat", "version": "1"}});
        let initialized = self
            .call("initialize", handshake, left(deadline), false, false, true)
            .await
            .map_err(|error| error.message)?;
        if !initialized.is_object() {
            return Err("MCP initialization returned an invalid result".into());
        }
        self.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await
            .map_err(|error| error.message)?;
        let mut tools = Vec::new();
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let page = self
                .call("tools/list", params, left(deadline), false, false, true)
                .await
                .map_err(|error| error.message)?;
            let Some(listed) = page["tools"].as_array() else {
                return Err("MCP tools/list returned an invalid result".into());
            };
            tools.extend(listed.iter().filter(|tool| model_visible(tool)).cloned());
            if tools.len() > SERVER_TOOLS_MAX {
                return Err(format!(
                    "MCP server offers more than {SERVER_TOOLS_MAX} tools"
                ));
            }
            let Some(next) = page.get("nextCursor") else {
                return Ok(tools);
            };
            let next = next
                .as_str()
                .filter(|next| !next.is_empty() && cursors.insert((*next).to_owned()))
                .ok_or("MCP tools/list returned an invalid pagination cursor")?;
            cursor = Some(next.to_owned());
        }
        Err("MCP tools/list exceeded the pagination limit".into())
    }
}

/// A tool an app keeps to itself is never offered to the model.
fn model_visible(tool: &Value) -> bool {
    tool["_meta"]["ui"]["visibility"]
        .as_array()
        .is_none_or(|list| list.iter().any(|who| who == "model"))
}
