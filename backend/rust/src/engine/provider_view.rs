use serde_json::{Map, Value};

/// Projects registry-generated engine descriptions for a client-scoped session.
pub fn member_instances(described: &[Map<String, Value>]) -> Vec<Map<String, Value>> {
    described
        .iter()
        .map(|source| {
            let mut row = Map::from_iter([("readOnly".to_owned(), Value::Bool(true))]);
            for key in ["instanceId", "driverKind", "displayName", "models"] {
                if let Some(value) = source.get(key) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            for key in ["icon", "access", "capabilities"] {
                if let Some(value) = source.get(key).filter(|value| present(value)) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            if source.get("ownSignIn").is_some_and(present) {
                row.insert("ownSignIn".to_owned(), Value::Bool(true));
                if let Some(auth) = source.get("authentication").filter(|value| present(value)) {
                    row.insert("authentication".to_owned(), auth.clone());
                }
            }
            let mut snapshot = Map::new();
            if let Some(saved) = source.get("snapshot") {
                if let Some(state) = saved.get("state") {
                    snapshot.insert("state".to_owned(), state.clone());
                }
                if let Some(authenticated) = saved.get("authenticated").and_then(Value::as_bool) {
                    snapshot.insert("authenticated".to_owned(), Value::Bool(authenticated));
                }
            }
            row.insert("snapshot".to_owned(), Value::Object(snapshot));
            row
        })
        .collect()
}

fn present(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        _ => true,
    }
}

#[cfg(unix)]
use super::{
    engine_status,
    provider_fleet::{ProviderFleet, ProviderInstance, driver_name},
    startup_catalog::{self, ModelCatalog},
};
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use std::{collections::HashMap, fs::File};

#[cfg(unix)]
pub fn describe_instances(
    root: &File,
    fleet: &ProviderFleet,
    official: Option<&ModelCatalog>,
) -> Vec<Map<String, Value>> {
    let targets: HashMap<_, _> = fleet
        .instances
        .iter()
        .filter(|entry| entry.enabled && !entry.hidden && driver_name(&entry.driver).is_some())
        .map(|entry| {
            (
                entry.id.as_str(),
                (
                    entry.driver.as_str(),
                    entry.cli.as_deref().or(cli_default(&entry.driver)),
                ),
            )
        })
        .collect();
    let mut saved: HashMap<_, _> = engine_status::read(root, |id| targets.get(id).copied())
        .into_iter()
        .collect();
    fleet
        .instances
        .iter()
        .filter(|entry| !entry.hidden)
        .map(|entry| {
            let known = driver_name(&entry.driver).is_some();
            let mut row = Map::from_iter([
                ("instanceId".into(), json!(entry.id)),
                ("driverKind".into(), json!(entry.driver)),
                (
                    "displayName".into(),
                    json!(if known || entry.configured_name {
                        &entry.display_name
                    } else {
                        &entry.driver
                    }),
                ),
                (
                    "access".into(),
                    json!(
                        entry
                            .access
                            .as_deref()
                            .unwrap_or_else(|| driver_access(&entry.driver))
                    ),
                ),
                (
                    "snapshot".into(),
                    saved
                        .remove(&entry.id)
                        .map_or_else(|| unavailable(entry, known), |status| json!(status)),
                ),
            ]);
            let cache = known
                .then(|| {
                    startup_catalog::read_instance(root, &entry.id)
                        .ok()
                        .flatten()
                })
                .flatten();
            let catalog = endpoint_catalog(entry)
                .or_else(|| cache.map(|entry| json!(entry.catalog)))
                .or_else(|| {
                    entry
                        .allows_anonymous_codex_catalog()
                        .then(|| official.map(|catalog| json!(catalog)))
                        .flatten()
                })
                .or_else(|| bundled_catalog(entry));
            row.insert(
                "models".into(),
                catalog.unwrap_or_else(|| json!({"default": "", "options": []})),
            );
            if let Some(enabled) = entry.enabled_setting {
                row.insert("enabled".into(), json!(enabled));
            }
            if let Some(icon) = &entry.icon {
                row.insert("icon".into(), icon.clone());
            }
            if let Some(cli) = &entry.cli {
                row.insert("cli".into(), json!(cli));
            }
            if let Some(cli) = cli_default(&entry.driver) {
                row.insert("cliDefault".into(), json!(cli));
            }
            row.insert("cliCandidates".into(), json!([]));
            if let Some(capabilities) = capabilities(entry, known) {
                row.insert("capabilities".into(), capabilities);
            }
            row
        })
        .collect()
}

#[cfg(unix)]
fn unavailable(entry: &ProviderInstance, known: bool) -> Value {
    let reason = if !known {
        format!(
            "unknown driver \"{}\" — kept as configured, unavailable here",
            entry.driver
        )
    } else if !entry.enabled {
        "Disabled in config".into()
    } else {
        "Engine status has not been checked".into()
    };
    json!({"state": "unavailable", "reason": reason})
}

#[cfg(unix)]
fn cli_default(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "claudeAgent" => "claude",
        "codex" => "codex",
        _ => return None,
    })
}

#[cfg(unix)]
fn driver_access(driver: &str) -> &'static str {
    match driver {
        "minimax" | "qwenAgent" | "hermesAgent" | "piAgent" | "ompAgent" | "customAcp" => "custom",
        "openai-compat" | "grok" | "mistral" | "cerebras" | "groq" | "greenference" | "modelgo"
        | "meta" => "api",
        _ => "subscription",
    }
}

#[cfg(unix)]
fn endpoint_catalog(entry: &ProviderInstance) -> Option<Value> {
    let default = entry.endpoint_models.first()?;
    let options: Vec<_> = entry
        .endpoint_models
        .iter()
        .map(|id| json!({"id": id, "label": id, "custom": true}))
        .collect();
    Some(json!({"default": default, "options": options}))
}

#[cfg(unix)]
fn bundled_catalog(entry: &ProviderInstance) -> Option<Value> {
    if entry.driver == "grok" {
        return Some(json!({
            "default": "grok-4.7",
            "options": [
                {"id": "grok-4.7", "label": "Grok 4.7", "contextWindow": 500000},
                {"id": "grok-4", "label": "Grok 4"},
                {"id": "grok-4-fast", "label": "Grok 4 Fast"},
                {"id": "grok-3-mini", "label": "Grok 3 Mini"}
            ]
        }));
    }
    let cli_default = match entry.driver.as_str() {
        "copilotAgent" => Some(("auto", "Auto")),
        "commandCodeAgent" => Some(("agent-default", "Command Code default")),
        "kiroAgent" => Some(("agent-default", "Kiro default")),
        "devinAgent" => Some(("agent-default", "Devin default")),
        "minimaxCodeAgent" => Some(("agent-default", "MiniMax Code default")),
        "qoderAgent" => Some(("agent-default", "Qoder default")),
        "clineAgent" => Some(("cline-default", "Cline default (configured)")),
        _ => None,
    };
    if let Some((id, label)) = cli_default {
        return Some(json!({"default": id, "options": [{"id": id, "label": label}]}));
    }
    let acp_options: &[(&str, &str)] = match entry.driver.as_str() {
        "deepseekAgent" => &[
            ("deepseek-official/deepseek-v4-flash", "DeepSeek-V4-Flash"),
            ("deepseek-official/deepseek-flash", "DeepSeek-V4.1-Flash"),
            ("deepseek-official/deepseek-v4-pro", "DeepSeek-V4-Pro"),
        ],
        "mistralVibeAgent" => &[
            ("mistral-medium-3.5", "Mistral Medium 3.5"),
            ("mistral-medium", "Mistral Medium"),
            ("mistral-large", "Mistral Large"),
            ("codestral", "Codestral"),
            ("zai-glm-5-3", "Z.ai GLM 5.3"),
            ("zai-glm-5-3-flash", "Z.ai GLM 5.3 Flash"),
        ],
        _ => &[],
    };
    if let Some((default, _)) = acp_options.first() {
        let options: Vec<_> = acp_options
            .iter()
            .map(|(id, label)| json!({"id": id, "label": label}))
            .collect();
        return Some(json!({"default": default, "options": options}));
    }
    if entry.driver == "ompAgent" {
        return Some(json!({
            "default": "agent-default",
            "options": [{"id": "agent-default", "label": "OMP default (configured)", "custom": true}]
        }));
    }
    let fallback: &[(&str, &str, Option<u64>)] = match entry.driver.as_str() {
        "cerebras" => &[
            ("gpt-oss-120b", "GPT OSS 120B", Some(65536)),
            ("qwen-3.8-27b", "Qwen3.8 27B", Some(65536)),
        ],
        "groq" => &[
            ("openai/gpt-oss-120b", "GPT OSS 120B", Some(131072)),
            ("openai/gpt-oss-20b", "GPT OSS 20B", Some(131072)),
        ],
        "greenference" => &[
            ("greenference/glm-5.3-flash", "GLM 5.3 Flash", Some(1048576)),
            ("greenference/qwen3.6-27b", "Qwen3.6 27B", Some(262144)),
            ("greenference/gemma-4-31b-it", "Gemma 4 31B", Some(262144)),
            ("greenference/glm-4.7-flash", "GLM 4.7 Flash", Some(131072)),
            ("greenference/qwen3-14b", "Qwen3 14B", Some(41000)),
        ],
        "mistral" => &[
            ("mistral-large-latest", "Mistral Large (latest)", None),
            ("mistral-small-latest", "Mistral Small (latest)", None),
        ],
        _ => &[],
    };
    if let Some((default, _, _)) = fallback.first() {
        let preferred = entry.preferred_model.as_deref().unwrap_or(default);
        let mut options = Vec::with_capacity(fallback.len() + 1);
        if !fallback.iter().any(|(id, _, _)| *id == preferred) {
            options.push(json!({"id": preferred, "label": preferred}));
        }
        options.extend(fallback.iter().map(|(id, label, context)| {
            let mut model = json!({"id": id, "label": label});
            if let Some(context) = context {
                model["contextWindow"] = json!(context);
            }
            model
        }));
        return Some(json!({"default": preferred, "options": options}));
    }
    let engine = match entry.driver.as_str() {
        "claudeAgent" => "claude",
        "grokAgent" => "grok",
        "grokBuild" => "grokBuild",
        "kimiAgent" => "kimi",
        "antigravityAgent" => "antigravity",
        _ => return None,
    };
    manifest_catalog(engine, None).map(|catalog| json!(catalog))
}

/// An engine's models in the manifest this build ships, as Node's `bundledEngineCatalog`.
#[cfg(unix)]
pub fn bundled_engine_catalog(engine: &str) -> Option<ModelCatalog> {
    Some(manifest_catalog(engine, None)?.without_older())
}

#[cfg(unix)]
pub fn bundled_claude_catalog(version: Option<[u32; 3]>) -> Option<ModelCatalog> {
    Some(manifest_catalog("claude", version)?.without_older())
}

#[cfg(unix)]
fn manifest_catalog(engine: &str, version: Option<[u32; 3]>) -> Option<ModelCatalog> {
    use super::claude_invocation::parse_version;
    static BUNDLED_MANIFEST: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let manifest = BUNDLED_MANIFEST.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../server/model-manifest/model-manifest.json"
        ))
        .expect("bundled model manifest")
    });
    let section = &manifest["engines"][engine];
    let default = section["default"].as_str()?;
    let current: Vec<_> = section["models"]
        .as_array()?
        .iter()
        .filter(|model| model["status"] == "current")
        .collect();
    let lines: Vec<_> = current
        .iter()
        .filter_map(|model| model_line(model["id"].as_str()?))
        .collect();
    let options: Vec<_> = current
        .iter()
        .map(|model| {
            let mut option = Map::from_iter([
                ("id".into(), model["id"].clone()),
                ("label".into(), model["name"].clone()),
            ]);
            for key in ["contextWindow", "variants"] {
                if let Some(value) = model.get(key) {
                    option.insert(key.to_owned(), value.clone());
                }
            }
            if model["id"] != default
                && let Some((line, version)) = model["id"].as_str().and_then(model_line)
                && lines
                    .iter()
                    .any(|(other, newer)| *other == line && newer_version(newer, &version))
            {
                option.insert("older".into(), json!(true));
            }
            if let Some(floor) = model["minCliVersion"].as_str()
                && let Some(version) = version
                && parse_version(floor).is_some_and(|floor| version < floor)
            {
                option.insert("needsCliUpdate".into(), json!(floor));
            }
            option
        })
        .collect();
    let usable = |option: &&Map<String, Value>| !option.contains_key("needsCliUpdate");
    let default = if options
        .iter()
        .filter(usable)
        .any(|option| option["id"] == default)
    {
        default
    } else {
        options
            .iter()
            .find(usable)
            .and_then(|option| option["id"].as_str())
            .unwrap_or(default)
    };
    ModelCatalog::from_value(json!({"default": default, "options": options}))
}

#[cfg(unix)]
fn model_line(id: &str) -> Option<(String, Vec<u64>)> {
    let (base, suffix) = match id.find('[') {
        Some(at) if id.ends_with(']') => id.split_at(at),
        _ => (id, ""),
    };
    let numeric = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<_> = base.split(['-', '.']).collect();
    let version: Vec<_> = parts
        .iter()
        .copied()
        .filter(numeric)
        .filter_map(|part| part.parse().ok())
        .collect();
    if version.is_empty() {
        return None;
    }
    let line: Vec<_> = parts.into_iter().filter(|part| !numeric(part)).collect();
    Some((line.join("-") + suffix, version))
}

#[cfg(unix)]
fn newer_version(a: &[u64], b: &[u64]) -> bool {
    let at = |version: &[u64], index: usize| version.get(index).copied().unwrap_or(0);
    (0..a.len().max(b.len()))
        .map(|index| at(a, index).cmp(&at(b, index)))
        .find(|order| order.is_ne())
        .is_some_and(std::cmp::Ordering::is_gt)
}

#[cfg(unix)]
fn capabilities(entry: &ProviderInstance, known: bool) -> Option<Value> {
    if !known {
        return Some(json!({"computerMcp": false, "agentsMcp": false, "localComputerMcp": false}));
    }
    let (steer_images, background_text) = match entry.driver.as_str() {
        "claudeAgent" => (true, true),
        "codex" => (false, true),
        _ => return None,
    };
    Some(json!({
        "computerMcp": true, "agentsMcp": true, "composioMcp": true, "phoneMcp": true,
        "deviceMcp": true, "dataMcp": true, "emailMcp": true, "browserMcp": true,
        "images": true, "nativeImageInput": true, "effortLevels": ["low", "medium", "high", "xhigh", "max"],
        "modelVariants": false, "queueing": true, "steerImages": steer_images, "localComputerMcp": true,
        "approvalReview": steer_images, "backgroundText": background_text,
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_model_with_a_newer_one_in_its_line_is_older_unless_it_is_the_default() {
        for (engine, expected) in [
            (
                "claude",
                &[
                    "claude-fable-5-1",
                    "claude-fable-5",
                    "claude-opus-5",
                    "claude-sonnet-5",
                    "claude-haiku-4-5",
                    "claude-opus-4-8",
                    "claude-opus-4-7",
                    "claude-opus-4-6",
                    "claude-opus-4-5",
                    "claude-sonnet-4-6",
                ][..],
            ),
            ("grok", &["grok-4.6", "grok-4.5"]),
            ("kimi", &[]),
        ] {
            let catalog = json!(manifest_catalog(engine, None).unwrap());
            let older: Vec<_> = catalog["options"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|option| option["older"] == true)
                .map(|option| option["id"].as_str().unwrap())
                .collect();
            assert_eq!(older, expected, "{engine}");
        }
    }
}
