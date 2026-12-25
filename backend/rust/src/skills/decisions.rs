//! `appendDecision` of pinned Node's `decision-log.ts`: one redacted row per decision in `<data>/decisions/<YYYY-MM>.ndjson`
//! (UTC month). Pruning old months is not done here.

use std::io::Write;
use std::path::Path;

use serde_json::{Map, Value};

use crate::template_privacy::redact_credentials;

fn redacted(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_credentials(&text, &[])),
        Value::Array(items) => Value::Array(items.into_iter().map(redacted).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key, redacted(value)))
                .collect(),
        ),
        other => other,
    }
}

thread_local! {
    static ACTOR: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

/// `withDecisionActor`: while this lives, the decisions the person makes on this thread name who made them.
pub struct ActorGuard(Option<Value>);

impl ActorGuard {
    pub fn new(actor: Value) -> Self {
        Self(ACTOR.with(|slot| slot.replace(Some(actor))))
    }
}

impl Drop for ActorGuard {
    fn drop(&mut self) {
        ACTOR.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub fn append(data_dir: &Path, row: Map<String, Value>) -> std::io::Result<()> {
    let now = jiff::Timestamp::now();
    let at = super::learned::iso_now();
    let mut record = Map::new();
    record.insert("at".into(), Value::String(at));
    record.extend(row);
    if record.get("source").and_then(Value::as_str) == Some("user")
        && !record.contains_key("actor")
        && let Some(actor) = ACTOR.with(|slot| slot.borrow().clone())
    {
        record.insert("actor".into(), actor);
    }
    let record = redacted(Value::Object(record));
    let dir = data_dir.join("decisions");
    super::files::make_private_dir(&dir)?;
    let month = now.strftime("%Y-%m").to_string();
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(dir.join(format!("{month}.ndjson")))?;
    file.write_all(format!("{record}\n").as_bytes())
}
