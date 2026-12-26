//! An ACP engine's part of a turn: what its driver is handed, and Node's split of the system prompt
//! (`drivers/prompt-split.ts`, `drivers/acp/session-system.ts`).
use super::RunningTurn;
use super::engine_turn::{Built, EngineHost, Inputs, instance_env, integrations, settings_of};
use crate::workspace::folder;
use base64::Engine as _;
use omb_backend::{
    acp,
    engine::{
        claude_invocation::{model_selection, resume_cursor},
        droid_catalog,
        prompt::{build_for_claude, recovery_text},
    },
    workspace_lease::WorkspaceLease,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io, path::PathBuf, sync::Arc};

/// `replayed`: how many of the leading pictures are earlier messages', sent again.
pub(super) fn prepare(
    inputs: Inputs<'_>,
    engine: acp::Engine,
    replayed: usize,
) -> io::Result<Built> {
    let Inputs {
        lease,
        host,
        config,
        workspace,
        input,
        bot,
        thread,
        instance_id,
        transcript,
        private_folder,
        pictures,
        mounts,
    } = inputs;
    let chosen = thread
        .model_selection
        .as_ref()
        .filter(|selection| !selection.is_null())
        .or(bot.model_selection.as_ref());
    if chosen.is_some_and(|selection| !selection["variant"].is_null()) {
        return Err(unsupported("model variants are not supported here yet"));
    }
    let prompt =
        build_for_claude(workspace, input, thread, &instance_id, true).map_err(io::Error::other)?;
    let selection = model_selection(bot, thread).map_err(io::Error::other)?;
    let (fresh, external) =
        thread.replay_reasons(&instance_id, input.history.has_prior_user_message());
    let cursor = (prompt.allow_resume && !thread.rewound && !fresh && !external)
        .then(|| resume_cursor(thread, &instance_id))
        .flatten();
    let cwd = input
        .cwd
        .and_then(|path| path.to_str())
        .unwrap_or(private_folder);
    let mut turn = json!({
        "threadId": thread.thread_id, "botId": input.bot_id, "text": prompt.text, "cwd": cwd,
        "approvalMode": "ask", "system": prompt.system,
    });
    for (key, value) in [
        (
            "model",
            selection
                .as_ref()
                .map(|selection| selection.model.clone())
                .filter(|model| !model.is_empty()),
        ),
        (
            "effort",
            selection
                .as_ref()
                .and_then(|selection| selection.effort.clone())
                .filter(|effort| !effort.is_empty()),
        ),
        ("resumeCursor", cursor.map(str::to_owned)),
        (
            "recoveryText",
            cursor.and_then(|_| recovery_text(input, &transcript)),
        ),
    ] {
        if let Some(value) = value {
            turn[key] = json!(value);
        }
    }
    turn["integrations"] = integrations(
        mounts
            .into_iter()
            .filter(|(name, _)| matches!(*name, "agents" | "data"))
            .collect(),
    );
    let entry = &config["instances"][instance_id.as_str()];
    let mut env_of_instance = instance_env(entry);
    // Node turns Grok's own media tools off where a picture could not land in the reply, which here is always.
    if engine.kind() == "grokAgent" {
        for name in ["GROK_IMAGE_GEN", "GROK_IMAGE_EDIT", "GROK_VIDEO_GEN"] {
            env_of_instance.set(name, "false".to_owned());
        }
    }
    let split = Split::new(
        lease,
        engine,
        (&thread.thread_id, cursor),
        (
            &prompt.system,
            &prompt.stable,
            &prompt.volatile,
            &prompt.text,
        ),
    )?;
    let images = pictures
        .iter()
        .map(image_block)
        .collect::<io::Result<_>>()?;
    Ok(Built {
        turn,
        engine: EngineHost::Acp {
            host: Box::new(acp::Host {
                instance_id: instance_id.clone(),
                data_dir: lease.configured_directory().to_owned(),
                home: PathBuf::from(&host.home),
                env: host.env.clone(),
                instance_env: env_of_instance,
                augmented_path: host.augmented_path.clone(),
                engine_tag: host.engine_tag.clone(),
                version: crate::environment::version_for(
                    host.env.get("OMB_APP_VERSION").map(String::as_str),
                ),
                usage_data: droid_catalog::usage_data_on(config, &host.env),
                pi_extension: None,
                // Security: bots ask before every command, so an engine that runs some unasked is refused.
                unasked_commands: false,
            }),
            engine,
            config: acp::Config::parse(&settings_of(entry)).map_err(io::Error::other)?,
            split,
            images,
            replayed,
        },
        instance_id,
        rewound: thread.rewound,
    })
}

/// Node's `readAcpImageBlocks`, over a picture the attachment store already vouched for.
fn image_block(picture: &Value) -> io::Result<Value> {
    let path = picture["path"].as_str().unwrap_or_default();
    Ok(json!({
        "type": "image",
        "data": base64::engine::general_purpose::STANDARD.encode(std::fs::read(path)?),
        "mimeType": picture["mime"],
    }))
}

fn unsupported(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, why)
}

const FOLDER: &str = "prompt-split";
const RE_ANCHOR_TURNS: u64 = 8;
const COLLAPSE_RATIO: f64 = 0.6;
const UPDATED: &str = "Context from OpenMausBot updated since this conversation started; it replaces any earlier copy:";
const CLEARED: &str = "The OpenMausBot context notes from earlier in this conversation have been cleared; the standing instructions still apply.";

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn receipt_name(scope: &str, thread: &str, session: &str) -> String {
    let key = json!([thread, session]).to_string();
    format!("{}.json", digest(&json!([scope, key]).to_string()))
}

fn read_receipt(lease: &WorkspaceLease, name: &str) -> Option<Value> {
    let root = lease.open_root().ok()?;
    let dir = folder::ensure_private_dir(&root, FOLDER).ok()?;
    let bytes = folder::read(&dir, name, 64 * 1024).ok()?;
    let receipt: Value = omb_backend::json_input::from_slice(&bytes).ok()?;
    (receipt["stable"].is_string() && receipt["volatile"].is_string()).then_some(receipt)
}

/// Node's `splitSessionPrompt` for a resumed session: the message with the changed notes ahead of it, or none when the
/// whole prompt is due again.
fn bare_turn(previous: &Value, stable: &str, volatile: &str, text: &str) -> Option<(String, u64)> {
    let since = previous["turnsSinceFull"].as_u64().unwrap_or(0);
    if previous["stable"] != digest(stable).as_str() || since >= RE_ANCHOR_TURNS {
        return None;
    }
    let note = if previous["volatile"] == digest(volatile).as_str() {
        String::new()
    } else if !volatile.trim().is_empty() {
        format!("{UPDATED}\n\n{}", volatile.trim())
    } else if previous["volatile"] != digest("").as_str() {
        CLEARED.to_owned()
    } else {
        String::new()
    };
    let text = match (note.is_empty(), text.is_empty()) {
        (true, _) => text.to_owned(),
        (false, true) => note,
        (false, false) => format!("{note}\n\n{text}"),
    };
    Some((text, since + 1))
}

/// What one turn records of the prompt it sent, once it ends well.
pub(super) struct Split {
    scope: &'static str,
    thread: String,
    cursor: Option<String>,
    stable: String,
    volatile: String,
    previous: Option<Value>,
    resumed: Option<(String, u64)>,
    peak: Option<f64>,
    last: Option<u64>,
    compacted: bool,
}

impl Split {
    fn new(
        lease: &WorkspaceLease,
        engine: acp::Engine,
        (thread, cursor): (&str, Option<&str>),
        (system, stable, volatile, text): (&str, &str, &str, &str),
    ) -> io::Result<Option<Self>> {
        // Hermes rotates its session when it compresses, which this driver does not report: it gets the whole prompt.
        if engine.kind() == "hermesAgent" || system.is_empty() {
            return Ok(None);
        }
        lease.ensure_current()?;
        let scope = engine.kind();
        let previous =
            cursor.and_then(|session| read_receipt(lease, &receipt_name(scope, thread, session)));
        let resumed = previous
            .as_ref()
            .and_then(|previous| bare_turn(previous, stable, volatile, text));
        let peak = previous.as_ref().and_then(|previous| {
            previous["peakUsed"]
                .as_f64()
                .or_else(|| previous["lastUsed"].as_f64())
        });
        Ok(Some(Self {
            scope,
            thread: thread.to_owned(),
            cursor: cursor.map(str::to_owned),
            stable: stable.to_owned(),
            volatile: volatile.to_owned(),
            previous,
            resumed,
            peak,
            last: None,
            compacted: false,
        }))
    }

    pub(super) fn resumed_prompt(&self) -> Option<String> {
        self.resumed.as_ref().map(|(text, _)| text.clone())
    }

    /// The engine said how full its context is; a collapse means it compacted.
    pub(super) fn used(&mut self, used: u64) {
        if used == 0 {
            return;
        }
        let now = used as f64;
        if self.peak.is_some_and(|peak| now < peak * COLLAPSE_RATIO) {
            self.compacted = true;
        }
        if self.peak.is_none_or(|peak| now > peak) {
            self.peak = Some(now);
        }
        self.last = Some(used);
    }

    fn write(&self, lease: &WorkspaceLease, session: &str) -> io::Result<()> {
        lease.ensure_current()?;
        let dir = folder::ensure_private_dir(&lease.open_root()?, FOLDER)?;
        let name = receipt_name(self.scope, &self.thread, session);
        if self.compacted {
            return match rustix::fs::unlinkat(&dir, name.as_str(), rustix::fs::AtFlags::empty()) {
                Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
                Err(cause) => Err(cause.into()),
            };
        }
        let same = self.cursor.as_deref() == Some(session);
        let since = self
            .resumed
            .as_ref()
            .filter(|_| same)
            .map_or(0, |(_, since)| *since);
        let mut receipt = json!({
            "stable": digest(&self.stable), "volatile": digest(&self.volatile), "turnsSinceFull": since,
        });
        let previous = self.previous.as_ref().filter(|_| same);
        if let Some(last) = self
            .last
            .or_else(|| previous.and_then(|previous| previous["lastUsed"].as_u64()))
        {
            receipt["lastUsed"] = json!(last);
        }
        if let Some(peak) = self.peak {
            receipt["peakUsed"] = json!(peak as u64);
        }
        folder::write_private_atomic(&dir, &name, ".split-", receipt.to_string().as_bytes())
    }

    pub(super) async fn commit(self, turn: &Arc<RunningTurn>, session: String) {
        let owner = turn.clone();
        let written = tokio::task::spawn_blocking(move || {
            let held = owner.conversations.writable.lease.blocking_lock();
            self.write(&held, &session)
        })
        .await
        .map_err(io::Error::other)
        .and_then(|written| written);
        if let Err(cause) = written {
            eprintln!("Claude dispatch: could not record the prompt sent: {cause}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_turn_carries_only_what_changed_until_the_prompt_is_due_again() {
        let previous = |volatile: &str, since: u64| json!({"stable": digest("s"), "volatile": digest(volatile), "turnsSinceFull": since});
        assert_eq!(
            bare_turn(&previous("v", 0), "s", "v", "hi"),
            Some(("hi".to_owned(), 1))
        );
        assert_eq!(
            bare_turn(&previous("v", 2), "s", " w ", "hi"),
            Some((format!("{UPDATED}\n\nw\n\nhi"), 3))
        );
        assert_eq!(
            bare_turn(&previous("v", 0), "s", "", "hi"),
            Some((format!("{CLEARED}\n\nhi"), 1))
        );
        assert_eq!(bare_turn(&previous("v", 8), "s", "v", "hi"), None);
        assert_eq!(bare_turn(&previous("v", 0), "other", "v", "hi"), None);
    }

    #[test]
    fn a_receipt_is_written_read_and_dropped_after_a_compaction() {
        let directory = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(directory.path()).unwrap();
        let name = receipt_name("qwenAgent", "thread", "session");
        let mut split = Split {
            scope: "qwenAgent",
            thread: "thread".into(),
            cursor: None,
            stable: "s".into(),
            volatile: "v".into(),
            previous: None,
            resumed: None,
            peak: None,
            last: None,
            compacted: false,
        };
        split.used(100);
        split.write(&lease, "session").unwrap();
        let receipt = read_receipt(&lease, &name).unwrap();
        assert_eq!(receipt["turnsSinceFull"], 0);
        assert_eq!(receipt["peakUsed"], 100);
        split.used(10);
        split.write(&lease, "session").unwrap();
        assert!(read_receipt(&lease, &name).is_none());
    }
}
