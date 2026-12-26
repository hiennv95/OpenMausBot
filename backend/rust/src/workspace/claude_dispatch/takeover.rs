use super::{RunningTurn, codex_notice};
use crate::workspace::{folder, now_ms};
use omb_backend::limit_takeover::{Failovers, Holds, Scope};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::Value;
use std::{io, sync::Arc};

const HOLDS: &str = "limit-takeover-holds.json";
const FAILOVERS: &str = "limit-failovers.json";
const MAX_FILE: usize = 4 * 1024 * 1024;

pub(super) enum Change {
    Refused(Scope, Option<u64>, Vec<String>),
    SignedOut,
    Worked,
}

impl Change {
    pub(super) fn for_event(event: &Value, setup: Option<&str>) -> Option<Self> {
        match event["type"].as_str()? {
            "runtime.error" => {
                let scope = match event["limit"].as_str()? {
                    "model" => Scope::Model,
                    "credits" => Scope::Credits,
                    _ => return None,
                };
                let models = event["limitModels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect();
                Some(Self::Refused(
                    scope,
                    event["limitResetsAt"].as_u64(),
                    models,
                ))
            }
            "turn.completed" if event["ok"] == true && event["stopReason"] != "cancelled" => {
                Some(Self::Worked)
            }
            "turn.completed"
                if codex_notice::signed_out_stop(
                    event["stopReason"].as_str(),
                    setup.unwrap_or_default(),
                ) =>
            {
                Some(Self::SignedOut)
            }
            _ => None,
        }
    }

    fn save(
        self,
        lease: &WorkspaceLease,
        bot: &str,
        instance: &str,
        model: &str,
        now: u64,
    ) -> io::Result<()> {
        lease.ensure_current()?;
        let root = lease.open_root()?;
        let mut holds = match folder::read(&root, HOLDS, MAX_FILE) {
            Ok(bytes) => Holds::parse(&bytes, now),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Holds::default(),
            Err(e) => return Err(e),
        };
        let save = |holds: &Holds| {
            folder::write_private_atomic(
                &root,
                HOLDS,
                ".limit-takeover-holds-",
                holds.text().as_bytes(),
            )
        };
        match self {
            Self::Refused(scope, reset, names) => {
                if names.is_empty() && model.is_empty() {
                    return Ok(());
                }
                let models: Vec<_> = names.iter().map(String::as_str).collect();
                holds.hold_models(
                    instance,
                    if models.is_empty() {
                        std::slice::from_ref(&model)
                    } else {
                        &models
                    },
                    scope,
                    reset,
                    now,
                );
            }
            Self::SignedOut => {
                holds.note_signed_out(instance, now);
            }
            Self::Worked => {
                let signed_in = holds.still_signed_out(instance);
                let freed = holds.worked(instance, model);
                if signed_in || !freed.is_empty() {
                    save(&holds)?;
                }
                codex_notice::worked(&root, bot, instance, model, signed_in, &freed)?;
                if !freed.is_empty() {
                    let bytes = match folder::read(&root, FAILOVERS, MAX_FILE) {
                        Ok(bytes) => bytes,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                        Err(e) => return Err(e),
                    };
                    let mut rows = Failovers::parse(&bytes);
                    let mut changed = false;
                    for (provider, id) in freed {
                        changed |= rows.released(&provider, &id, now);
                    }
                    if changed {
                        folder::write_private_atomic(
                            &root,
                            FAILOVERS,
                            ".limit-failovers-",
                            rows.text().as_bytes(),
                        )?;
                    }
                }
                return Ok(());
            }
        }
        save(&holds)
    }
}

pub(super) async fn record(turn: &Arc<RunningTurn>, instance: &str, model: &str, change: Change) {
    let lease = turn.conversations.writable.lease.clone();
    let bot = turn.target.bot_id.clone();
    let (instance, model) = (instance.to_owned(), model.to_owned());
    let result = tokio::task::spawn_blocking(move || {
        let held = lease.blocking_lock();
        change.save(&held, &bot, &instance, &model, now_ms()?)
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        eprintln!("Could not save this engine's usage holds");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn stopped_turns_and_billing_errors_do_not_change_holds() {
        assert!(
            Change::for_event(
                &json!({"type":"turn.completed","ok":true,"stopReason":"cancelled"}),
                None
            )
            .is_none()
        );
        assert!(
            Change::for_event(
                &json!({"type":"turn.completed","ok":false,"stopReason":"auth_required"}),
                Some("out of credits")
            )
            .is_none()
        );
        assert!(
            Change::for_event(&json!({"type":"runtime.error","limit":"engine"}), None).is_none()
        );
    }

    #[test]
    fn holds_persist_until_the_affected_account_or_model_works() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lease = WorkspaceLease::acquire(root).unwrap();
        let change = |event| Change::for_event(&event, None).unwrap();
        let now = 1_800_000_000_000;
        change(json!({"type":"runtime.error","limit":"credits","limitModels":["base","fast"],"limitResetsAt":now+5000}))
            .save(&lease, "bot", "codex", "base", now).unwrap();
        change(json!({"type":"runtime.error","limit":"model"}))
            .save(&lease, "bot", "codex", "other", now)
            .unwrap();
        change(json!({"type":"turn.completed","ok":false,"stopReason":"auth_required"}))
            .save(&lease, "bot", "codex", "base", now)
            .unwrap();
        let read = || Holds::parse(&fs::read(root.join(HOLDS)).unwrap(), now + 1);
        let saved = read();
        assert!(saved.still_signed_out("codex"));
        assert_eq!(
            saved.model("codex", "fast", now).unwrap().resets_at,
            Some(now + 5000)
        );
        assert_eq!(
            fs::metadata(root.join(HOLDS)).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut rows = Failovers::default();
        rows.record(
            ("bot", "chat"),
            &json!({"instanceId":"codex","model":"base"}),
            &json!({"instanceId":"other","model":"other"}),
            Scope::Credits,
            Some(now + 5000),
            now,
        );
        fs::write(root.join(FAILOVERS), rows.text()).unwrap();
        let notices = root.join("limit-notices.json");
        fs::write(&notices, json!({"bot\0codex\0base":now+1,"every-bot\0signed-out\0codex":now+2,"other\0codex":now+3}).to_string()).unwrap();
        change(json!({"type":"turn.completed","ok":true}))
            .save(&lease, "bot", "codex", "fast", now + 1)
            .unwrap();
        let saved = read();
        assert!(!saved.still_signed_out("codex"));
        assert!(saved.model("codex", "base", now + 1).is_none());
        assert!(saved.model("codex", "fast", now + 1).is_none());
        assert!(saved.model("codex", "other", now + 1).is_some());
        let after: Value =
            serde_json::from_slice(&fs::read(root.join(FAILOVERS)).unwrap()).unwrap();
        assert_eq!(after[0]["resetsAt"], now + 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(notices).unwrap()).unwrap(),
            json!({"other\0codex":now+3})
        );
    }
}
