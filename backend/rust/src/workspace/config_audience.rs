use serde_json::{Value, json};

#[cfg(unix)]
pub(super) struct StandaloneConfig {
    owner: Value,
    client: Value,
}

#[cfg(unix)]
impl StandaloneConfig {
    pub(super) fn validate(owner: Value) -> Option<Self> {
        if !complete_standalone_status(&owner) {
            return None;
        }
        let client = client_status(owner.clone())?;
        Some(Self { owner, client })
    }

    pub(super) fn into_audiences(self) -> (Value, Value) {
        (self.owner, self.client)
    }
}

#[cfg(unix)]
fn complete_standalone_status(status: &Value) -> bool {
    // The renderer replaces these settings when a config event arrives.
    [
        "cloudStarter",
        "waitingForRoom",
        "pausedBots",
        "pausedByPerson",
        "heldBots",
        "xai",
        "mistral",
        "minimax",
        "cerebras",
        "groq",
        "greenference",
        "modelgo",
        "meta",
        "deepseek",
        "xResearch",
        "treg",
        "postiz",
        "hindsight",
        "anthropic",
        "openai",
        "openrouter",
        "fleet",
        "toolGroups",
        "edition",
        "budgets",
        "billing",
        "decisions",
        "safetyFloor",
        "privacy",
        "openaiCompat",
        "composio",
        "box",
        "vps",
        "opencodeGo",
        "tts",
        "decider",
        "helpers",
        "imageGen",
        "videoGen",
        "savedKeys",
        "live",
        "profile",
        "managedPolicy",
        "language",
        "computerName",
        "everyBotRules",
        "rooms",
        "mcp",
        "automaticRecovery",
        "threadTitles",
        "cacheKeepWarm",
        "teammateSkills",
        "newBots",
        "threads",
        "localVm",
        "features",
        "onboarding",
        "browserEngine",
        "browserProfiles",
        "signIn",
        "membership",
        "workspaceBanner",
    ]
    .iter()
    .all(|field| status.get(field).is_some())
}

// The publisher must explicitly supply a server-assembled status. Persisted settings contain credentials.
pub(super) fn client_status(client: Value) -> Option<Value> {
    for field in ["vps", "browserProfiles", "box"] {
        client.get(field)?;
    }
    redact_client_status(client)
}

pub(super) fn redact_client_status(mut client: Value) -> Option<Value> {
    if client.get("team").is_some()
        || client["cloudHome"] == true
        || !client["savedKeys"].is_object()
    {
        return None;
    }
    strip_hints(&mut client);
    let fields = client.as_object_mut()?;

    let edition = fields.get_mut("edition")?.as_object_mut()?;
    edition.retain(|key, _| matches!(key.as_str(), "edition" | "features"));

    if let Some(vps) = fields.get_mut("vps") {
        let vps = vps.as_object_mut()?;
        vps.retain(|key, _| matches!(key.as_str(), "configured" | "memoryGb" | "cpus"));
        vps.insert("sshAlias".into(), json!(""));
        vps.insert("servers".into(), json!([]));
    }

    let opencode = fields.get_mut("opencodeGo")?.as_object_mut()?;
    opencode.retain(|key, _| key == "configured");
    opencode.insert("providerKeys".into(), json!([]));

    let compat = fields.get_mut("openaiCompat")?.as_object_mut()?;
    compat.retain(|key, _| matches!(key.as_str(), "configured" | "url" | "customHeaders"));
    if let Some(headers) = compat.get_mut("customHeaders") {
        let enabled = headers.get("enabled")?.as_bool()?;
        let entries = headers.get("headers")?.as_array()?;
        *headers = json!({ "configured": enabled && !entries.is_empty() });
    }

    let profile = fields.get_mut("profile")?.as_object_mut()?;
    profile.retain(|key, value| {
        key == "name" || (key == "avatarUrl" && value.as_str().is_some_and(|url| !url.is_empty()))
    });
    profile.insert("email".into(), json!(""));

    if let Some(profiles) = fields.get_mut("browserProfiles") {
        for profile in profiles.as_array_mut()? {
            profile.as_object_mut()?.remove("partitionId");
        }
    }
    if let Some(account) = fields.get_mut("box") {
        account.as_object_mut()?.remove("signIn");
    }
    fields.get_mut("live")?.as_object_mut()?.retain(|key, _| {
        !matches!(
            key.as_str(),
            "azureEndpoint" | "azureDeployment" | "customEndpoint" | "customModel"
        )
    });
    fields.insert("signIn".into(), json!({ "admins": [], "members": [] }));
    fields.remove("everyBotRules");
    Some(client)
}

fn strip_hints(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.remove("last4");
            fields.values_mut().for_each(strip_hints);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_hints),
        _ => (),
    }
}
