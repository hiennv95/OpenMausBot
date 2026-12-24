//! Where a Skill Burger's steps really run (`skill-burger/executors.ts` of pinned Node). Security invariant: a replay is
//! never allowed more than the bot's own call was: a page opens in the bot's own browser through its internal route, and
//! a file is written only inside the conversation's folder.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::skill_burger::runner::{Exec, ShellInput, StepExecutors, Stop};
use crate::skills::folder::unsafe_name;

const FILE_OUTSIDE: &str = "a saved step writes files only inside this conversation's folder";
const FILE_NAME: &str =
    "a saved step's file name must be one the folders store as an ordinary file";
/// The bot box a command must run in is the open #9726: a step's command never runs outside it.
pub const SHELL_NOT_PORTED: &str =
    "a saved step's command runs only in the bot box, which this build does not have yet (#9726)";
pub const APP_NOT_PORTED: &str = "a saved step's app action goes through the connectors gate, which this build does not have yet";

/// What an internal route answered.
pub struct Answer {
    pub ok: bool,
    pub body: Value,
    pub status: Option<u16>,
}

/// Posts `body` to one of the server's internal routes as this turn, with a capability of `kind` ("agents",
/// "connectors", "computer" or "browser"); with no body, a GET.
pub trait InternalRoutes: Send + Sync {
    fn call(&self, kind: &str, path: &str, body: Option<&Value>, stop: &Stop) -> Answer;
}

pub struct Executors {
    pub bot_id: String,
    /// The conversation's folder: files are written under it.
    pub cwd: PathBuf,
    pub internal: Arc<dyn InternalRoutes>,
}

/// `path.resolve(root, path)` on POSIX: lexical, without touching the disk.
fn resolve(root: &Path, path: &str) -> PathBuf {
    let mut out = PathBuf::from("/");
    let joined = if path.starts_with('/') {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

fn is_inside(root: &Path, candidate: &Path) -> bool {
    candidate.starts_with(root)
}

/// `writeInside`.
pub fn write_inside(cwd: &Path, path: &str, content: &str) -> Exec {
    let root = match cwd.canonicalize() {
        Ok(root) => root,
        Err(error) => return Exec::failed(error.to_string()),
    };
    let target = resolve(&root, path);
    let inside = match target.strip_prefix(&root) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.to_string_lossy().into_owned(),
        _ => return Exec::failed(FILE_OUTSIDE),
    };
    if inside.split('/').any(unsafe_name) {
        return Exec::failed(FILE_NAME);
    }
    let dir = target.parent().unwrap_or(&root).to_path_buf();
    let mut cur = dir.clone();
    while cur != root {
        match fs::symlink_metadata(&cur) {
            Err(error) if error.kind() == ErrorKind::NotFound => match cur.parent() {
                Some(parent) if parent != cur => cur = parent.to_path_buf(),
                _ => return Exec::failed(FILE_OUTSIDE),
            },
            Err(_) => return Exec::failed(FILE_OUTSIDE),
            Ok(_) => {
                if !cur.canonicalize().is_ok_and(|real| is_inside(&root, &real)) {
                    return Exec::failed(FILE_OUTSIDE);
                }
                break;
            }
        }
    }
    if let Err(error) = fs::create_dir_all(&dir) {
        return Exec::failed(error.to_string());
    }
    if !dir.canonicalize().is_ok_and(|real| is_inside(&root, &real)) {
        return Exec::failed(FILE_OUTSIDE);
    }
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => return Exec::failed(FILE_OUTSIDE),
        Err(error) if error.kind() != ErrorKind::NotFound => return Exec::failed(FILE_OUTSIDE),
        _ => {}
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&target);
    let mut file = match file {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Exec::failed(FILE_OUTSIDE);
        }
        Err(error) => return Exec::failed(error.to_string()),
    };
    if let Err(error) = file.write_all(content.as_bytes()) {
        return Exec::failed(error.to_string());
    }
    Exec::Ok(Value::String(inside))
}

/// JavaScript's `String(value)` for what a route answered.
fn js_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_text(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

/// `callText`: the text of an MCP tools/call answer, or its error.
pub fn call_text(frame: &Value) -> Exec {
    if let Some(error) = frame
        .get("error")
        .filter(|error| error.is_object())
        .and_then(|error| error["message"].as_str())
    {
        return Exec::failed(error);
    }
    let result = frame.get("result").filter(|result| result.is_object());
    let text = result
        .and_then(|result| result["content"].as_array())
        .into_iter()
        .flatten()
        .filter(|part| part.is_object())
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if result.is_some_and(|result| result["isError"] == true) {
        return Exec::failed(if text.is_empty() {
            "the call failed".to_owned()
        } else {
            text
        });
    }
    Exec::Ok(Value::String(text))
}

fn rpc_id() -> u64 {
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u64::from(u32::from_le_bytes(bytes)) % 1_000_000_000
}

impl StepExecutors for Executors {
    fn shell(&self, _input: ShellInput, _stop: &Stop) -> Exec {
        Exec::failed(SHELL_NOT_PORTED)
    }

    fn app(
        &self,
        _app: &str,
        _tool: &str,
        _args: &Value,
        _account: Option<&str>,
        _stop: &Stop,
        _max_bytes: usize,
    ) -> Exec {
        Exec::failed(APP_NOT_PORTED)
    }

    fn browser(&self, url: &str, place: &str, stop: &Stop) -> Exec {
        let cloud = place == "vm";
        let frame = json!({
            "jsonrpc": "2.0", "id": rpc_id(), "method": "tools/call",
            "params": { "name": if cloud { "open_url" } else { "agent_browser_open" }, "arguments": { "url": url } },
        });
        let (kind, path) = if cloud {
            ("computer", "/api/internal/computer/mcp")
        } else {
            ("browser", "/api/internal/browser/mcp")
        };
        let answer = self.internal.call(kind, path, Some(&frame), stop);
        if answer.ok {
            return call_text(&answer.body);
        }
        match answer.body.get("error").filter(|error| !error.is_null()) {
            Some(error) => Exec::failed(js_text(error)),
            None => Exec::failed(if cloud {
                "the cloud computer isn't available"
            } else {
                "the browser isn't available"
            }),
        }
    }

    fn file(&self, path: &str, content: &str, _stop: &Stop) -> Exec {
        write_inside(&self.cwd, path, content)
    }
}
