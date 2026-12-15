use super::{CompanionRead, workspace_grant};
use crate::desktop::Desktop;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{Mode, OFlags};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
struct Settings {
    desktop: Arc<Desktop>,
    lease: Arc<Mutex<WorkspaceLease>>,
}

pub(super) fn router(desktop: Arc<Desktop>, lease: Arc<Mutex<WorkspaceLease>>) -> Router {
    Router::new()
        .route("/api/instances/hidden", get(hidden))
        .with_state(Settings { desktop, lease })
}

async fn hidden(
    State(settings): State<Settings>,
    headers: HeaderMap,
    companion: Option<Extension<CompanionRead>>,
    method: Method,
) -> Response {
    let grant = match workspace_grant(&settings.desktop, &headers, true, companion) {
        Ok(grant) => grant,
        Err(refusal) => return *refusal,
    };
    if method != Method::GET {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no route: {method} /api/instances/hidden")})),
        )
            .into_response();
    }
    let instances = {
        let lease = settings.lease.lock().await;
        load(lease.directory())
    };
    grant.response(match instances {
        Ok(instances) => Json(json!({ "instances": instances })).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Provider settings could not be read"})),
        )
            .into_response(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HiddenInstance {
    instance_id: String,
    driver_kind: String,
    display_name: String,
}

#[derive(Default, Deserialize)]
struct StoredSettings<'a> {
    #[serde(borrow)]
    instances: Option<&'a serde_json::value::RawValue>,
}

fn load(directory: &Path) -> io::Result<Vec<HiddenInstance>> {
    let bytes = read_config(directory)?;
    Ok(stored_instances(&bytes)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(id, raw)| project(id, raw.get()))
        .collect())
}

fn read_config(directory: &Path) -> io::Result<Vec<u8>> {
    let file = match rustix::fs::open(
        directory.join("config.json"),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    Ok(bytes)
}

type StoredInstances<'a> = Vec<(String, &'a serde_json::value::RawValue)>;

fn stored_instances(bytes: &[u8]) -> Option<StoredInstances<'_>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    match serde_json::from_slice::<StoredSettings<'_>>(bytes)
        .ok()?
        .instances
    {
        Some(instances) => serde_json::Deserializer::from_str(instances.get())
            .deserialize_map(InstanceOrder)
            .ok(),
        None => Some(Vec::new()),
    }
}

pub(super) fn has_native_codex(directory: &Path) -> bool {
    let Ok(bytes) = read_config(directory) else {
        return false;
    };
    let Some(instances) = stored_instances(&bytes) else {
        return false;
    };
    instances.is_empty()
        || instances.into_iter().any(|(id, raw)| {
            if id == "chatgpt" {
                return false;
            }
            let Ok(row) = serde_json::from_str::<Value>(raw.get()) else {
                return false;
            };
            let settings = &row["config"];
            row["driver"] == "codex"
                && row["enabled"] != false
                && row["hidden"] != true
                && row["environment"]["CODEX_HOME"]
                    .as_str()
                    .unwrap_or("")
                    .is_empty()
                && settings.get("authMode").is_none()
                && settings["endpoint"].is_null()
                && settings["managed"].is_null()
                && (settings["cli"].is_null() || settings["cli"] == "codex")
        })
}

struct InstanceOrder;

impl<'de> Visitor<'de> for InstanceOrder {
    type Value = StoredInstances<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a provider instance map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
        let mut instances = HashMap::new();
        while let Some((id, value)) =
            entries.next_entry::<String, &serde_json::value::RawValue>()?
        {
            let next = instances.len();
            instances.entry(id).or_insert((next, value)).1 = value;
        }
        let mut instances: Vec<_> = instances.into_iter().collect();
        // JavaScript enumerates canonical array indices first, then other ids in insertion order.
        instances.sort_unstable_by_key(|(id, (position, _))| {
            let index = id
                .parse::<u32>()
                .ok()
                .filter(|index| index.to_string() == *id)
                .unwrap_or(u32::MAX);
            (index, *position)
        });
        Ok(instances
            .into_iter()
            .filter_map(|(id, (_, raw))| (id != "__proto__").then_some((id, raw)))
            .collect())
    }
}

fn project(instance_id: String, raw: &str) -> Option<HiddenInstance> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StoredInstance {
        driver: Value,
        #[serde(default)]
        display_name: Value,
        #[serde(default)]
        hidden: Value,
    }
    let row: StoredInstance = serde_json::from_str(raw).ok()?;
    if row.hidden != true {
        return None;
    }
    let driver_kind = row.driver.as_str()?;
    if driver_kind.is_empty() || driver_kind == "boxAgent" {
        return None;
    }
    let display_name = row
        .display_name
        .as_str()
        .unwrap_or_else(|| match (instance_id.as_str(), driver_kind) {
            ("chatgpt", "codex") => "ChatGPT plan",
            ("openai", "openai-compat") => "OpenAI",
            ("openrouter", "openai-compat") => "OpenRouter",
            ("claudeApi", "claudeAgent") => "Claude (API key)",
            ("xaiApi", "grok") => "xAI",
            _ => driver_name(driver_kind).unwrap_or(&instance_id),
        })
        .to_owned();
    Some(HiddenInstance {
        instance_id,
        driver_kind: driver_kind.to_owned(),
        display_name,
    })
}

fn driver_name(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "grok" => "Grok (API)",
        "grokBuild" => "Grok Build",
        "grokAgent" => "Grok (SuperGrok)",
        "geminiAgent" => "Gemini",
        "kimiAgent" => "Kimi",
        "droidAgent" => "Droid",
        "opencodeGo" => "OpenCode",
        "qwenAgent" => "Qwen",
        "hermesAgent" => "Hermes",
        "clineAgent" => "Cline",
        "copilotAgent" => "GitHub Copilot",
        "commandCodeAgent" => "Command Code",
        "minimaxCodeAgent" => "MiniMax Code",
        "qoderAgent" => "Qoder",
        "kiroAgent" => "Kiro",
        "devinAgent" => "Devin",
        "ompAgent" => "OMP",
        "mistralVibeAgent" => "Mistral (Vibe)",
        "customAcp" => "Custom (ACP)",
        "piAgent" => "pi",
        "openai-compat" => "Other (OpenAI-compatible)",
        "claudeAgent" => "Claude",
        "codex" => "Codex",
        "antigravityAgent" => "Google Gemini (Antigravity)",
        "minimax" => "MiniMax (API)",
        "mistral" => "Mistral (API)",
        "cerebras" => "Cerebras (API)",
        "groq" => "Groq (API)",
        "greenference" => "Greenference (API)",
        "modelgo" => "ModelGo (API)",
        "meta" => "Meta Muse (API)",
        "museCode" => "Muse Code",
        "deepseekAgent" => "DeepSeek Harness",
        _ => return None,
    })
}
