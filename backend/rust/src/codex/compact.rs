//! The engine's own compaction of a conversation's native thread, on the app-server its last turn left running. Pinned
//! Node: `server/drivers/codex-compact.ts`. Nothing here starts a process: with any doubt that the next turn would carry
//! the thread on, the compaction does not run and the process is ended.
use super::instructions;
use super::warm::{Kept, Warm, absorb, end, send};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::io::AsyncReadExt;

const TIMEOUT: Duration = Duration::from_secs(120);
const INTERRUPT_GRACE: Duration = Duration::from_millis(750);

struct Line<'a> {
    kept: &'a mut Kept,
    buffer: Vec<u8>,
}

impl Line<'_> {
    fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.kept.next_id;
        self.kept.next_id += 1;
        send(
            &self.kept.process,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        );
        id
    }

    /// The next message from the process; a request of its own is refused on the way.
    async fn next(&mut self) -> Result<Value, &'static str> {
        loop {
            while let Some(at) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=at).collect();
                if let Some(reply) = absorb(self.kept, &line, 0) {
                    send(&self.kept.process, &reply);
                    continue;
                }
                if let Ok(message) =
                    crate::json_input::from_str::<Value>(&String::from_utf8_lossy(&line))
                {
                    return Ok(message);
                }
            }
            if self.buffer.len() > super::run::MAX_LINE {
                return Err("codex failed during compaction");
            }
            let process = &mut self.kept.process;
            let mut out = [0u8; 16 * 1024];
            let mut err = [0u8; 8 * 1024];
            tokio::select! {
                read = process.stdout.read(&mut out) => match read {
                    Ok(n @ 1..) => self.buffer.extend_from_slice(&out[..n]),
                    _ => return Err("codex exited during compaction"),
                },
                read = process.stderr.read(&mut err), if process.stderr_open => {
                    if !matches!(read, Ok(n) if n > 0) {
                        process.stderr_open = false;
                    }
                }
            }
        }
    }

    async fn answer(&mut self, id: i64) -> Result<Value, &'static str> {
        loop {
            let message = self.next().await?;
            if message["method"].is_null() && message["id"] == id {
                return message
                    .get("result")
                    .cloned()
                    .ok_or("Codex refused the request");
            }
        }
    }
}

/// `thread/compact/start` (codex-cli 0.171.0): the request answers at once, then the thread runs a turn of its own with
/// a `contextCompaction` item.
async fn run(line: &mut Line<'_>, turn: &mut Option<String>) -> Result<(), &'static str> {
    let cwd = line.kept.cwd.clone();
    let id = line.request("config/read", json!({"cwd": cwd, "includeLayers": false}));
    let read = line.answer(id).await?;
    if read.get("config") != Some(&line.kept.config) {
        return Err("the Codex configuration changed since its last turn");
    }
    if !line.kept.contract.unchanged_outside() {
        return Err("the Codex setup changed since its last turn");
    }
    let native = line.kept.native.clone();
    let request = line.request("thread/compact/start", json!({"threadId": native}));
    let mut compacted = false;
    loop {
        let message = line.next().await?;
        if message["method"].is_null() {
            if message["id"] == request && message.get("result").is_none() {
                return Err("Codex refused the compaction request");
            }
            continue;
        }
        let params = &message["params"];
        if params["threadId"] != native.as_str() {
            continue;
        }
        let ours = |id: &Value| turn.as_deref().is_some_and(|turn| *id == turn);
        match message["method"].as_str() {
            Some("turn/started") if turn.is_none() => {
                *turn = params["turn"]["id"].as_str().map(str::to_owned);
            }
            Some("item/completed")
                if ours(&params["turnId"]) && params["item"]["type"] == "contextCompaction" =>
            {
                compacted = true;
            }
            Some("turn/completed") if ours(&params["turn"]["id"]) => {
                return (compacted && params["turn"]["status"] == "completed")
                    .then_some(())
                    .ok_or("the compaction turn ended without compacting");
            }
            _ => {}
        }
    }
}

/// Compacts the native thread kept for `key` (instance, conversation). `stop` interrupts it. The process stays for the
/// next turn only when the compaction completed.
pub async fn compact(
    warm: &Arc<Warm>,
    key: (&str, &str),
    data_dir: &Path,
    stop: impl Future<Output = ()>,
) -> Result<(), &'static str> {
    let mut kept = warm
        .lend(key)
        .await
        .ok_or("no kept Codex process holds this session")?;
    let mut turn = None;
    let mut line = Line {
        kept: &mut kept,
        buffer: Vec::new(),
    };
    line.buffer = std::mem::take(&mut line.kept.process.line);
    let ran = {
        let stopped = tokio::select! {
            ran = tokio::time::timeout(TIMEOUT, run(&mut line, &mut turn)) => {
                Ok(ran.unwrap_or(Err("timed out")))
            }
            () = stop => Err("stopped"),
        };
        match stopped {
            Ok(ran) => ran,
            Err(why) => {
                if let Some(turn) = turn {
                    let native = line.kept.native.clone();
                    let id = line.request(
                        "turn/interrupt",
                        json!({"threadId": native, "turnId": turn}),
                    );
                    let _ = tokio::time::timeout(INTERRUPT_GRACE, line.answer(id)).await;
                }
                Err(why)
            }
        }
    };
    let rest = std::mem::take(&mut line.buffer);
    kept.process.line = rest;
    match ran {
        Ok(()) => {
            instructions::note_compaction(data_dir, key.1, &kept.native);
            let reread = kept.next_id;
            kept.next_id += 1;
            let cwd = kept.cwd.clone();
            send(
                &kept.process,
                &json!({"jsonrpc": "2.0", "id": reread, "method": "config/read", "params": {"cwd": cwd, "includeLayers": false}}),
            );
            warm.keep(key, kept, reread);
            Ok(())
        }
        Err(why) => {
            end(kept.process).await;
            Err(why)
        }
    }
}
