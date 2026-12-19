use super::*;
use rustix::fs::{AtFlags, renameat, unlinkat};
use serde_json::json;
use std::io::{Read, Seek, SeekFrom, Write};

const MAX_RECORD: usize = 4 * 1024 * 1024;
const DEFAULT_CAP: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Kind {
    Canonical,
    Native,
}

impl Audit {
    pub(in crate::workspace) fn thread_event(&self, thread: &str, event: Value, held: &[&str]) {
        let _ = self.thread_line(Kind::Canonical, thread, event, held);
    }

    pub(in crate::workspace) fn native(
        &self,
        thread: &str,
        direction: &str,
        line: &[u8],
        held: &[&str],
    ) {
        if line.len() > MAX_RECORD {
            return;
        }
        let Ok(mut message) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if direction == "out" && message["type"] != "user" {
            return;
        }
        if matches!(
            message["type"].as_str(),
            Some("control_request" | "control_response")
        ) {
            return;
        }
        if message["type"] == "stream_event" && message["event"]["type"] == "content_block_delta" {
            return;
        }
        without_inline_data(&mut message, 0);
        let Ok(now) = now_ms().and_then(|now| {
            timestamp(
                &rusqlite::Connection::open_in_memory().map_err(io::Error::other)?,
                now,
            )
        }) else {
            return;
        };
        let entry =
            json!({"at": now, "dir": direction, "source": "claude.sdk.message", "msg": message});
        let _ = self.thread_line(Kind::Native, thread, entry, held);
    }

    fn thread_line(
        &self,
        kind: Kind,
        thread: &str,
        mut row: Value,
        held: &[&str],
    ) -> io::Result<()> {
        if thread.is_empty()
            || !thread
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        activity::redact(&mut row, false, held);
        let mut bytes = serde_json::to_vec(&row)?;
        if bytes.len() > MAX_RECORD {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        bytes.push(b'\n');
        let _guard = self.threads.lock().expect("thread journal lock");
        let folder = match kind {
            Kind::Canonical => "events",
            Kind::Native => "native",
        };
        let directory = folder::ensure_private_dir(&self.workspace, folder)?;
        let name = format!("{thread}.ndjson");
        let mut file = File::from(openat(
            &directory,
            name.as_str(),
            OFlags::WRONLY
                | OFlags::CREATE
                | OFlags::APPEND
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let info = file.metadata()?;
        if !info.is_file() || info.nlink() != 1 || info.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid thread journal",
            ));
        }
        file.write_all(&bytes)?;
        let cap = folder::read(&self.workspace, "config.json", 1024 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|config| {
                config["threads"]["eventLogMaxBytes"]
                    .as_f64()
                    .filter(|cap| cap.is_finite() && *cap > 0.0)
                    .map(|cap| cap as u64)
            })
            .unwrap_or(DEFAULT_CAP);
        if file.metadata()?.len() > cap {
            trim(&directory, &name, (cap / 2).max(1))?;
        }
        Ok(())
    }
}

fn without_inline_data(value: &mut Value, depth: usize) {
    if depth > 12 {
        return;
    }
    match value {
        Value::String(text)
            if text.encode_utf16().count() > 1024
                && text.starts_with("data:")
                && text.find(";base64,").is_some_and(|at| at <= 105) =>
        {
            *text = format!("[data URL: {} chars]", text.encode_utf16().count());
        }
        Value::Array(items) => {
            for item in items {
                without_inline_data(item, depth + 1);
            }
        }
        Value::Object(fields) => {
            let image = fields
                .get("media_type")
                .or_else(|| fields.get("mimeType"))
                .or_else(|| fields.get("mime_type"))
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.starts_with("image/"));
            let kind = fields.get("type").and_then(Value::as_str).unwrap_or("");
            let inline = image || matches!(kind, "image" | "base64");
            let image = image || kind == "image";
            for (name, item) in fields {
                if name == "data"
                    && inline
                    && item
                        .as_str()
                        .is_some_and(|text| text.encode_utf16().count() > 1024)
                {
                    let count = item.as_str().expect("inline data").encode_utf16().count();
                    *item = json!(format!(
                        "[{} data: {count} base64 chars]",
                        if image { "image" } else { "base64" }
                    ));
                } else {
                    without_inline_data(item, depth + 1);
                }
            }
        }
        _ => (),
    }
}

fn trim(directory: &File, name: &str, keep: u64) -> io::Result<()> {
    let mut source = File::from(openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let size = source.metadata()?.len();
    let mut offset = size.saturating_sub(keep);
    source.seek(SeekFrom::Start(offset))?;
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        if let Some(at) = buffer[..count].iter().position(|byte| *byte == b'\n') {
            offset += at as u64 + 1;
            break;
        }
        offset += count as u64;
    }
    if offset >= size {
        return Ok(());
    }
    source.seek(SeekFrom::Start(offset))?;
    let stage = format!(".thread-log-{}.trim", uuid::Uuid::new_v4());
    let result = (|| {
        let mut target = File::from(openat(
            directory,
            stage.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        io::copy(&mut source, &mut target)?;
        renameat(directory, stage.as_str(), directory, name)?;
        Ok(())
    })();
    let _ = unlinkat(directory, stage.as_str(), AtFlags::empty());
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn native_journal_redacts_keys_held_values_and_inline_data_and_skips_fragments() {
        let directory = tempfile::tempdir().unwrap();
        let held = WorkspaceLease::acquire(directory.path()).unwrap();
        let audit = Audit::open(&held).unwrap();
        let payload = json!({"type": "assistant", "api_key": "tiny", "message": {"content": [
            {"type": "text", "text": "opaque-fixture-held-value"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "x".repeat(2048)}}
        ]}});
        audit.native(
            "thread",
            "in",
            payload.to_string().as_bytes(),
            &["opaque-fixture-held-value"],
        );
        audit.native("thread", "in", br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"text":"fragment"}}}"#, &[]);
        let text = fs::read_to_string(directory.path().join("native/thread.ndjson")).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(!text.contains("opaque-fixture-held-value"));
        assert!(!text.contains("tiny"));
        assert!(!text.contains(&"x".repeat(2048)));
        let saved: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(saved["msg"]["api_key"], "«redacted 4 chars»");
        assert_eq!(
            saved["msg"]["message"]["content"][1]["source"]["data"],
            "[image data: 2048 base64 chars]"
        );
    }

    #[test]
    fn thread_log_rotation_retains_recent_whole_records_in_private_files() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("config.json"),
            r#"{"threads":{"eventLogMaxBytes":240}}"#,
        )
        .unwrap();
        let held = WorkspaceLease::acquire(directory.path()).unwrap();
        let audit = Audit::open(&held).unwrap();
        for id in 0..20 {
            audit
                .thread_line(
                    Kind::Canonical,
                    "thread",
                    json!({"id": id, "message": "x".repeat(40)}),
                    &[],
                )
                .unwrap();
        }
        let file = directory.path().join("events/thread.ndjson");
        let bytes = fs::read(&file).unwrap();
        assert!(bytes.len() <= 240);
        let rows: Vec<Value> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.last().unwrap()["id"], 19);
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["id"].as_u64() < pair[1]["id"].as_u64())
        );
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o077, 0);
    }
}
