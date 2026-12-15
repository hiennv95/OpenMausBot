use crate::workspace::audit;
use serde::Serialize;
use serde_json::json;
use std::io;

#[derive(Clone, Copy, Serialize)]
pub(super) enum BotApiAction {
    #[serde(rename = "bot-api.on")]
    Enabled,
    #[serde(rename = "bot-api.off")]
    Disabled,
    #[serde(rename = "bot-api.new-key")]
    KeyRotated,
    #[serde(rename = "bot-api.acts-as-owner.off")]
    OwnerRevoked,
}

pub(super) fn bot_api(
    audit: &audit::Audit,
    id: &str,
    name: Option<&str>,
    actions: impl IntoIterator<Item = BotApiAction>,
) -> io::Result<()> {
    let mut target = json!({ "kind": "bot", "id": id });
    if let Some(name) = name {
        target["name"] = json!(name);
    }
    audit.append(audit::Journal::Settings, |at| {
        actions.into_iter().map(move |action| {
            json!({
                "at": at, "category": "bot-api", "action": action,
                "target": target, "actor": { "kind": "loopback" },
            })
        })
    })
}
