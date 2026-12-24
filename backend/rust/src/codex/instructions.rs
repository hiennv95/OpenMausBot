//! Codex owns the chat history; the receipt on disk only remembers which bot rules a native thread last carried.
use super::text::utf16_len;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const NATIVE_RULES_SEPARATOR: &str = "\n\n";
const NO_BOT_RULES: &str = "No OpenMausBot bot-specific instructions remain.";
const REPLACEMENT_PREFIX: &str = "The following replaces the previous developer instruction block supplied by OpenMausBot, including its native configured rules and bot-specific instructions. Other Codex instructions and permissions still apply.\n\n";
const LINUX_SANDBOX_NOTE: &str = "Shell commands here run in Codex's Linux sandbox: root-owned files appear owned by nobody (uid 65534) and the network may be blocked, so ssh and git over SSH can fail with \"Bad owner or permissions on /etc/ssh/...\". That is usually the sandbox, not a host fault: run them through an approved escalation outside the sandbox before calling it one.";

fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn sandbox_note(thread: &Value, turn: &Value) -> &'static str {
    if cfg!(not(target_os = "linux")) {
        return "";
    }
    if let Some(kind) = turn["sandboxPolicy"]["type"].as_str() {
        return if kind == "dangerFullAccess" || kind == "externalSandbox" {
            ""
        } else {
            LINUX_SANDBOX_NOTE
        };
    }
    if thread["permissions"].is_string() {
        return "";
    }
    match thread["sandbox"].as_str() {
        Some("danger-full-access") | None => "",
        Some(_) => LINUX_SANDBOX_NOTE,
    }
}

/// Native configured rules go last, keeping their precedence over the bot's.
pub(super) fn developer_instructions(
    config: &Value,
    bot: &str,
    sandbox_note: &str,
) -> Result<String, String> {
    let Some(config) = config.as_object() else {
        return Err(
            "Codex returned no effective configuration; cannot safely update bot instructions."
                .into(),
        );
    };
    let configured = match config.get("developer_instructions") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text,
        Some(_) => return Err(
            "Codex returned invalid developer instructions; cannot safely update bot instructions."
                .into(),
        ),
    };
    let trailing = [sandbox_note, configured]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(if trailing.is_empty() {
        bot.to_owned()
    } else {
        format!(
            "{}{NATIVE_RULES_SEPARATOR}{trailing}",
            if bot.is_empty() { NO_BOT_RULES } else { bot }
        )
    })
}

/// Providers merge developer content into one system prompt with a hard cap (GLM rejects above 100,000). Only Codex's own
/// ChatGPT login on OpenAI's provider was measured at 800,000.
pub(super) fn limit(chatgpt_login: bool, provider: Option<&str>) -> u64 {
    if chatgpt_login && provider == Some("openai") {
        800_000
    } else {
        85_000
    }
}

#[derive(Clone, Default)]
struct Receipt {
    instructions: String,
    volatile: Option<String>,
    launched_instructions: Option<String>,
    launched_length: Option<u64>,
    injected: Option<u64>,
}

impl Receipt {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("instructions".into(), json!(self.instructions));
        if let Some(volatile) = &self.volatile {
            map.insert("volatile".into(), json!(volatile));
        }
        if let Some(launched) = &self.launched_instructions {
            map.insert("launchedInstructions".into(), json!(launched));
        }
        if let Some(length) = self.launched_length {
            map.insert("launchedLength".into(), json!(length));
        }
        if let Some(injected) = self.injected {
            map.insert("injected".into(), json!(injected));
        }
        Value::Object(map)
    }
}

fn is_fingerprint(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn safe_count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}

fn parse_receipt(raw: &str) -> Result<Option<Receipt>, String> {
    let trimmed = super::text::trim(raw);
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_fingerprint(trimmed) {
        return Ok(Some(Receipt {
            instructions: trimmed.to_owned(),
            ..Receipt::default()
        }));
    }
    let Ok(Value::Object(record)) = crate::json_input::from_str::<Value>(trimmed) else {
        return Ok(None);
    };
    let Some(instructions) = record
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|text| is_fingerprint(text))
    else {
        return Ok(None);
    };
    let fingerprint = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| is_fingerprint(text))
            .map(str::to_owned)
    };
    let split = ["roster", "launchedRoster"]
        .iter()
        .any(|key| fingerprint(key).is_some())
        || ["sections", "launchedSections"].iter().any(|key| {
            record.get(*key).is_some_and(|v| {
                v.as_object().is_some_and(|m| {
                    m.values().all(|d| {
                        d.as_str().is_some_and(|s| {
                            s.len() == 16
                                && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                        })
                    })
                })
            })
        })
        || record.get("openings").is_some_and(Value::is_object);
    if split {
        return Err("This conversation's instruction receipt comes from a split prompt, which this driver does not support yet.".into());
    }
    let receipt = Receipt {
        instructions: instructions.to_owned(),
        volatile: fingerprint("volatile"),
        launched_instructions: fingerprint("launchedInstructions"),
        launched_length: record.get("launchedLength").and_then(safe_count),
        injected: record.get("injected").and_then(safe_count),
    };
    if receipt
        .volatile
        .as_deref()
        .is_some_and(|volatile| volatile != digest(""))
    {
        return Err("This conversation's instruction receipt comes from a split prompt, which this driver does not support yet.".into());
    }
    Ok(Some(receipt))
}

fn receipt_path(data_dir: &Path, key: &str, native_thread_id: &str) -> PathBuf {
    let name = serde_json::to_string(&[key, native_thread_id]).unwrap_or_default();
    data_dir
        .join("codex-instructions")
        .join(format!("{}.sha256", digest(&name)))
}

fn read_receipt(path: &Path) -> Result<Option<Receipt>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => parse_receipt(&raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let directory = path.parent().ok_or("receipt path has no folder")?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut file = tempfile::Builder::new()
        .prefix(".receipt-")
        .tempfile_in(directory)
        .map_err(|error| error.to_string())?;
    file.write_all(value.to_string().as_bytes())
        .map_err(|error| error.to_string())?;
    file.persist(path)
        .map_err(|error| error.error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// What a turn must still do after the receipt is read: send an update first, and write the receipt once Codex took the input.
pub(super) struct Sync {
    pub inject: Option<Value>,
    /// The session is replaced instead: its instructions would outgrow what the provider takes.
    pub reset: Option<&'static str>,
    path: PathBuf,
    previous: Option<Receipt>,
    after_inject: Option<Receipt>,
    committed: Option<Receipt>,
    pending: Option<Receipt>,
    persisted: Option<Receipt>,
}

pub(super) fn sync(
    data_dir: &Path,
    key: &str,
    native_thread_id: &str,
    instructions: &str,
    resumed: bool,
    limit: u64,
    can_reset: bool,
) -> Result<Sync, String> {
    let path = receipt_path(data_dir, key, native_thread_id);
    let previous = read_receipt(&path)?;
    let fingerprint = digest(instructions);
    let length = utf16_len(instructions) as u64;
    let injected = previous
        .as_ref()
        .and_then(|p| p.injected.or(p.launched_length))
        .unwrap_or(if resumed { length } else { 0 });
    let changed =
        resumed && previous.as_ref().map(|p| p.instructions.as_str()) != Some(fingerprint.as_str());
    let replacement = format!(
        "{REPLACEMENT_PREFIX}{}",
        if instructions.is_empty() {
            NO_BOT_RULES
        } else {
            instructions
        }
    );
    let replacement_length = utf16_len(&replacement) as u64;
    if can_reset && changed && injected + replacement_length > limit {
        return Ok(Sync {
            inject: None,
            reset: Some("instruction-overflow"),
            path,
            previous,
            after_inject: None,
            committed: None,
            pending: None,
            persisted: None,
        });
    }
    let launched_instructions = Some(fingerprint.clone());
    let launched_length = Some(length);
    let next_injected = if !resumed {
        length
    } else if changed {
        injected + replacement_length
    } else {
        injected
    };
    let acknowledged = Receipt {
        instructions: fingerprint.clone(),
        volatile: None,
        launched_instructions: launched_instructions
            .clone()
            .filter(|launched| *launched != fingerprint),
        launched_length,
        injected: Some(next_injected),
    };
    let launched_changed = launched_instructions
        .as_ref()
        .filter(|launched| **launched != fingerprint)
        != previous
            .as_ref()
            .and_then(|p| p.launched_instructions.as_ref())
        || launched_length != previous.as_ref().and_then(|p| p.launched_length);
    let pending = changed.then(|| Receipt {
        instructions: digest("\0unconfirmed"),
        volatile: previous.as_ref().and_then(|p| p.volatile.clone()),
        launched_instructions: previous.as_ref().map(|p| {
            p.launched_instructions
                .clone()
                .unwrap_or_else(|| p.instructions.clone())
        }),
        launched_length: previous.as_ref().and_then(|p| p.launched_length),
        injected: Some(injected + replacement_length),
    });
    let persisted = (!resumed || changed || launched_changed).then(|| Receipt {
        volatile: (resumed && !changed)
            .then(|| previous.as_ref().and_then(|p| p.volatile.clone()))
            .flatten(),
        ..acknowledged.clone()
    });
    let needs_commit = !resumed
        || changed
        || previous.as_ref().and_then(|p| p.volatile.as_deref()) != Some(digest("").as_str());
    let committed = needs_commit.then(|| Receipt {
        volatile: Some(digest("")),
        ..acknowledged.clone()
    });
    let inject = changed.then(|| json!({
        "threadId": native_thread_id,
        "items": [{"type": "message", "role": "developer", "content": [{"type": "input_text", "text": replacement}]}],
    }));
    Sync {
        inject,
        reset: None,
        path,
        previous,
        after_inject: None,
        committed,
        pending,
        persisted,
    }
    .start()
}

impl Sync {
    fn start(mut self) -> Result<Self, String> {
        if let Some(pending) = &self.pending {
            write_atomic(&self.path, &pending.to_json())?;
        }
        self.after_inject = self.persisted.clone();
        Ok(self)
    }

    /// Codex refused the update: the receipt goes back to what it was.
    pub fn refused(&self) {
        match &self.previous {
            Some(previous) => {
                let _ = write_atomic(&self.path, &previous.to_json());
            }
            None => {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    pub fn accepted(&self) -> Result<(), String> {
        match &self.after_inject {
            Some(receipt) => write_atomic(&self.path, &receipt.to_json()),
            None => Ok(()),
        }
    }

    /// Only after `turn/start` took the input may the receipt claim delivery.
    pub fn commit(&self) {
        if let Some(receipt) = &self.committed {
            let _ = write_atomic(&self.path, &receipt.to_json());
        }
    }
}

/// Codex compaction keeps only the thread's configured instructions, so the receipt returns to what the thread launched with.
pub(super) fn note_compaction(data_dir: &Path, key: &str, native_thread_id: &str) {
    let path = receipt_path(data_dir, key, native_thread_id);
    let Ok(Some(previous)) = read_receipt(&path) else {
        return;
    };
    let compacted = Receipt {
        instructions: previous
            .launched_instructions
            .clone()
            .unwrap_or(previous.instructions),
        volatile: None,
        launched_instructions: previous.launched_instructions,
        launched_length: previous.launched_length,
        injected: previous.launched_length,
    };
    let _ = write_atomic(&path, &compacted.to_json());
}
