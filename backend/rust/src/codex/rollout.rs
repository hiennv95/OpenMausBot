//! A tool call Codex could not route never reaches an MCP server and never becomes an app-server item: Codex answers the model
//! with "unsupported call: <tool>". The only trace is the thread's rollout file, so a turn reads what it appended there.
//! Pinned Node: `codex-unsupported-calls.ts`.
use super::preview::redact_text;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

/// A turn reads at most this much of what it appended, from its start.
const SCAN_MAX_BYTES: u64 = 16 * 1024 * 1024;
const MARKER: &[u8] = b"unsupported call: ";

/// Where the thread's rollout file ended when the turn started.
pub(super) struct Mark {
    path: PathBuf,
    offset: u64,
}

pub(super) fn mark(path: &Value) -> Option<Mark> {
    let path = PathBuf::from(path.as_str().filter(|path| !path.is_empty())?);
    let offset = fs::metadata(&path).ok()?.len();
    Some(Mark { path, offset })
}

fn tool_name(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("unsupported call: ")?;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || "_.:-".contains(c)))
        .unwrap_or(rest.len());
    (1..=200).contains(&end).then(|| &rest[..end])
}

fn output_text(output: &Value) -> String {
    match output {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| part["text"].as_str().unwrap_or_default())
            .collect(),
        Value::Object(_) => output["content"].as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

fn refused_tool(line: &[u8]) -> Option<String> {
    let record: Value = crate::json_input::from_slice(line).ok()?;
    if record["type"] != "response_item" || record["payload"]["type"] != "function_call_output" {
        return None;
    }
    tool_name(&output_text(&record["payload"]["output"])).map(str::to_owned)
}

/// The tools Codex refused in these rollout lines, each once, in the order it refused them. Only the lines that carry the
/// refusal are decoded.
fn calls_in(bytes: &[u8]) -> Vec<String> {
    let find = |from: usize| {
        bytes[from..]
            .windows(MARKER.len())
            .position(|window| window == MARKER)
            .map(|at| at + from)
    };
    let mut tools: Vec<String> = Vec::new();
    let mut at = find(0);
    while let Some(found) = at {
        let start = bytes[..found]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        let newline = bytes[found..].iter().position(|byte| *byte == b'\n');
        let end = newline.map_or(bytes.len(), |at| at + found);
        if let Some(tool) = refused_tool(&bytes[start..end])
            && !tools.contains(&tool)
        {
            tools.push(tool);
        }
        if newline.is_none() {
            break;
        }
        at = find(end);
    }
    tools
}

/// The tools Codex refused since `mark`; none when the file cannot be read. A rollout that is itself a symbolic link is not
/// read.
fn calls_since(mark: &Mark) -> Vec<String> {
    let Ok(mut file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&mark.path)
    else {
        return Vec::new();
    };
    let Ok(end) = file.metadata().map(|meta| meta.len()) else {
        return Vec::new();
    };
    // A file that shrank was replaced (compaction or a rebuild): read it from the top.
    let from = if end < mark.offset { 0 } else { mark.offset };
    let length = (end - from).min(SCAN_MAX_BYTES);
    if length == 0 || file.seek(SeekFrom::Start(from)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    match File::by_ref(&mut file).take(length).read_to_end(&mut bytes) {
        Ok(_) => calls_in(&bytes),
        Err(_) => Vec::new(),
    }
}

/// The `runtime.notice` fields for every call Codex refused since `mark`, so a dropped namespace is never silent.
pub(super) fn notice(mark: Option<&Mark>) -> Option<Value> {
    let tools = calls_since(mark?);
    if tools.is_empty() {
        return None;
    }
    let (key, words) = match tools.len() {
        1 => (
            "chat.notice.codexUnsupportedOne",
            "Codex could not run the tool {tools}",
        ),
        2..=6 => (
            "chat.notice.codexUnsupportedMany",
            "Codex could not run the tools {tools}",
        ),
        _ => (
            "chat.notice.codexUnsupportedMore",
            "Codex could not run the tools {tools} and {count} more",
        ),
    };
    let shown = redact_text(&tools.iter().take(6).cloned().collect::<Vec<_>>().join(", "));
    let mut params = json!({"tools": shown});
    let mut message = words.replace("{tools}", &shown);
    if tools.len() > 6 {
        let count = (tools.len() - 6).to_string();
        message = message.replace("{count}", &redact_text(&count));
        params["count"] = json!(redact_text(&count));
    }
    message.push_str(" (\"unsupported call\"): the AI provider sent the call back without the tool's app name, so it never reached the tool. Pick a model for this bot whose provider handles tool calls fully.");
    Some(json!({"message": message, "text": {"key": key, "params": params}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(output: Value) -> String {
        format!(
            "{}\n",
            json!({"type": "response_item", "payload": {"type": "function_call_output", "output": output}})
        )
    }

    #[test]
    fn only_the_refusals_since_the_mark_are_noticed_each_once() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("rollout.jsonl");
        fs::write(&path, line(json!("unsupported call: before"))).expect("write");
        let at = mark(&json!(path.to_string_lossy())).expect("mark");
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        for text in [
            line(json!("unsupported call: retry_thread")),
            line(json!([{"text": "unsupported call: "}, {"text": "a.b:c-d"}])),
            line(json!({"content": "unsupported call: retry_thread"})),
            line(json!("unsupported call: ")),
            "not json unsupported call: x\n".to_owned(),
            format!(
                "{}\n",
                json!({"type": "event", "payload": {"type": "function_call_output", "output": "unsupported call: z"}})
            ),
        ] {
            file.write_all(text.as_bytes()).expect("append");
        }
        assert_eq!(calls_since(&at), ["retry_thread", "a.b:c-d"]);
        let notice = notice(Some(&at)).expect("a notice");
        assert_eq!(notice["text"]["key"], "chat.notice.codexUnsupportedMany");
        assert_eq!(notice["text"]["params"]["tools"], "retry_thread, a.b:c-d");
        assert!(notice["message"].as_str().expect("message").starts_with(
            "Codex could not run the tools retry_thread, a.b:c-d (\"unsupported call\")"
        ));
    }

    #[test]
    fn a_replaced_file_is_read_from_the_top_and_a_link_is_not_read() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("rollout.jsonl");
        fs::write(&path, format!("{}{}", line(json!("x")), line(json!("y")))).expect("write");
        let at = mark(&json!(path.to_string_lossy())).expect("mark");
        fs::write(&path, line(json!("unsupported call: fresh"))).expect("replace");
        assert_eq!(calls_since(&at), ["fresh"]);
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&path, &link).expect("link");
        let through = Mark {
            path: link,
            offset: 0,
        };
        assert!(calls_since(&through).is_empty());
        assert!(notice(None).is_none());
    }
}
