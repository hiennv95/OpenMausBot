use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const DEFAULT_FLEET: &[(&str, &str)] = &[
    ("grokBuild", "grokBuild"),
    ("grok", "grokAgent"),
    ("kimi", "kimiAgent"),
    ("droid", "droidAgent"),
    ("githubCopilot", "copilotAgent"),
    ("commandCode", "commandCodeAgent"),
    ("kiro", "kiroAgent"),
    ("devin", "devinAgent"),
    ("claude", "claudeAgent"),
    ("codex", "codex"),
    ("chatgpt", "codex"),
    ("antigravity", "antigravityAgent"),
    ("opencodeGo", "opencodeGo"),
    ("openaiCompat", "openai-compat"),
    ("mistral", "mistral"),
    ("minimax", "minimax"),
    ("minimaxCode", "minimaxCodeAgent"),
    ("qoderCli", "qoderAgent"),
    ("mistralVibe", "mistralVibeAgent"),
    ("cerebras", "cerebras"),
    ("groq", "groq"),
    ("greenference", "greenference"),
    ("modelgo", "modelgo"),
    ("meta", "meta"),
    ("deepseek", "deepseekAgent"),
    ("museCode", "museCode"),
    ("openai", "openai-compat"),
    ("claudeApi", "claudeAgent"),
    ("xaiApi", "grok"),
    ("openrouter", "openai-compat"),
    ("qwen", "qwenAgent"),
    ("hermes", "hermesAgent"),
    ("cline", "clineAgent"),
    ("pi", "piAgent"),
    ("omp", "ompAgent"),
];

const PRODUCT_ADDITIONS: &[&str] = &[
    "grokBuild",
    "grok",
    "chatgpt",
    "githubCopilot",
    "commandCode",
    "kiro",
    "devin",
    "openaiCompat",
    "mistral",
    "minimax",
    "minimaxCode",
    "qoderCli",
    "cerebras",
    "groq",
    "greenference",
    "modelgo",
    "meta",
    "deepseek",
    "museCode",
    "openai",
    "claudeApi",
    "xaiApi",
    "openrouter",
    "qwen",
    "hermes",
    "cline",
    "pi",
    "omp",
    "mistralVibe",
];

pub struct ProviderInstance {
    pub id: String,
    pub driver: String,
    pub display_name: String,
    pub access: Option<String>,
    pub enabled: bool,
    pub hidden: bool,
    pub check_identity: Option<String>,
    pub(super) configured_name: bool,
    pub(super) enabled_setting: Option<bool>,
    pub(super) cli: Option<String>,
    pub(super) icon: Option<Value>,
    pub(super) preferred_model: Option<String>,
    pub(super) endpoint_models: Vec<String>,
    native_codex_routing: bool,
    home: Option<String>,
    codex_home: Option<String>,
}

impl ProviderInstance {
    pub fn cli_path(&self) -> Option<&str> {
        self.cli.as_deref()
    }
}

pub struct ProviderFleet {
    pub instances: Vec<ProviderInstance>,
    can_probe: bool,
}

impl ProviderFleet {
    pub fn native_codex_instances(&self) -> impl Iterator<Item = &ProviderInstance> {
        self.instances
            .iter()
            .filter(|entry| self.can_probe && entry.is_native_codex())
    }

    pub fn allows_anonymous_codex_catalog(&self) -> bool {
        self.can_probe
            && self
                .instances
                .iter()
                .any(ProviderInstance::allows_anonymous_codex_catalog)
    }
}

impl ProviderInstance {
    pub fn saved_display_name(&self) -> Option<&str> {
        self.configured_name.then_some(self.display_name.as_str())
    }

    fn new(id: String, driver: String, raw: Value, stored: Option<&RawValue>) -> Self {
        let check_identity = check_identity(&id, &driver, stored);
        let (name, builtin_access) = match (id.as_str(), driver.as_str()) {
            ("chatgpt", "codex") => (Some("ChatGPT plan"), None),
            ("openai", "openai-compat") => (Some("OpenAI"), Some("api")),
            ("openrouter", "openai-compat") => (Some("OpenRouter"), Some("api")),
            ("claudeApi", "claudeAgent") => (Some("Claude (API key)"), Some("api")),
            ("xaiApi", "grok") => (Some("xAI"), Some("api")),
            _ => (driver_name(&driver), None),
        };
        let display_name = raw["displayName"]
            .as_str()
            .unwrap_or_else(|| name.unwrap_or(&id))
            .to_owned();
        let access = raw["access"]
            .as_str()
            .filter(|value| matches!(*value, "subscription" | "custom" | "api"))
            .or(builtin_access)
            .map(str::to_owned);
        let config = &raw["config"];
        Self {
            home: raw["environment"]["HOME"].as_str().map(str::to_owned),
            codex_home: raw["environment"]["CODEX_HOME"].as_str().map(str::to_owned),
            native_codex_routing: config.get("authMode").is_none()
                && config["endpoint"].is_null()
                && config["managed"].is_null()
                && (config["cli"].is_null() || config["cli"] == "codex"),
            cli: config["cli"]
                .as_str()
                .filter(|cli| !cli.is_empty())
                .map(str::to_owned),
            icon: preset_icon(&raw["icon"]),
            preferred_model: config["model"]
                .as_str()
                .map(crate::js_data::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_owned),
            endpoint_models: config["endpointModels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect(),
            id,
            driver,
            display_name,
            access,
            configured_name: raw["displayName"].is_string(),
            enabled_setting: raw["enabled"].as_bool(),
            enabled: raw["enabled"] != false,
            hidden: raw["hidden"] == true,
            check_identity,
        }
    }

    pub fn allows_anonymous_codex_catalog(&self) -> bool {
        self.is_native_codex() && self.codex_home.as_deref().unwrap_or("").is_empty()
    }

    pub fn native_codex_home_overrides(&self) -> (Option<&str>, Option<&str>) {
        (self.home.as_deref(), self.codex_home.as_deref())
    }

    fn is_native_codex(&self) -> bool {
        self.driver == "codex"
            && self.id != "chatgpt"
            && self.enabled
            && !self.hidden
            && self.native_codex_routing
    }
}

#[derive(Default, Deserialize)]
struct StoredSettings<'a> {
    #[serde(borrow, default, deserialize_with = "present_instances")]
    instances: Option<&'a RawValue>,
}

fn present_instances<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(deserializer).map(Some)
}

type StoredInstances<'a> = Vec<(String, &'a RawValue)>;

pub fn provider_fleet(document: &[u8]) -> serde_json::Result<ProviderFleet> {
    let stored: StoredSettings<'_> = if document.is_empty() {
        StoredSettings::default()
    } else {
        serde_json::from_slice(document)?
    };
    let parsed = stored.instances.map_or_else(
        || Ok(Vec::new()),
        |instances| {
            serde_json::Deserializer::from_str(instances.get()).deserialize_map(InstanceOrder)
        },
    );
    let defaults_configured = parsed.as_ref().is_ok_and(Vec::is_empty);
    let mut fleet: Vec<_> = parsed
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(id, raw)| {
            let row: Value = serde_json::from_str(raw.get()).ok()?;
            let driver = row.get("driver")?.as_str()?.to_owned();
            (!driver.is_empty()).then(|| ProviderInstance::new(id, driver, row, Some(raw)))
        })
        .collect();
    if fleet.is_empty() {
        return Ok(ProviderFleet {
            instances: DEFAULT_FLEET
                .iter()
                .map(|&(id, driver)| {
                    ProviderInstance::new(id.to_owned(), driver.to_owned(), Value::Null, None)
                })
                .collect(),
            can_probe: defaults_configured,
        });
    }
    let has_product_engine = fleet
        .iter()
        .any(|entry| matches!(entry.id.as_str(), "claude" | "grok" | "grokBuild" | "codex"));
    fleet.retain(|entry| entry.driver != "boxAgent");
    if has_product_engine {
        for id in PRODUCT_ADDITIONS {
            if fleet.iter().any(|entry| entry.id == *id) {
                continue;
            }
            let (_, driver) = DEFAULT_FLEET
                .iter()
                .find(|(default_id, _)| default_id == id)
                .expect("product fleet entry");
            fleet.push(ProviderInstance::new(
                (*id).to_owned(),
                (*driver).to_owned(),
                Value::Null,
                None,
            ));
        }
    }
    Ok(ProviderFleet {
        instances: fleet,
        can_probe: true,
    })
}

#[derive(Default, Deserialize)]
struct CheckConfig<'a> {
    #[serde(borrow)]
    config: Option<&'a RawValue>,
    #[serde(borrow)]
    environment: Option<&'a RawValue>,
}

// Node's instanceConfigs can inject workspace credentials or rewrite the effective routing for other drivers.
fn check_identity(id: &str, driver: &str, stored: Option<&RawValue>) -> Option<String> {
    if id == "chatgpt"
        || !matches!(
            driver,
            "codex" | "geminiAgent" | "antigravityAgent" | "grokBuild" | "grokAgent"
        )
    {
        return None;
    }
    let fields: CheckConfig<'_> = serde_json::from_str(stored?.get()).ok()?;
    let config = fields.config.map_or("null", RawValue::get);
    let environment = fields.environment.map_or("{}", RawValue::get);
    let encoded = format!(
        "[{},{},{}]",
        serde_json::to_string(driver).ok()?,
        compact(config),
        compact(environment)
    );
    Some(format!("{:x}", Sha256::digest(encoded.as_bytes()))[..16].to_owned())
}

fn compact(json: &str) -> String {
    let (mut quoted, mut escaped) = (false, false);
    json.chars()
        .filter(|&character| {
            if quoted {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    quoted = false;
                }
                true
            } else {
                quoted = character == '"';
                !matches!(character, ' ' | '\t' | '\r' | '\n')
            }
        })
        .collect()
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

/// Whether Node has a built-in driver of this kind.
pub fn builtin_driver(driver: &str) -> bool {
    driver_name(driver).is_some()
}

pub(super) fn driver_name(driver: &str) -> Option<&'static str> {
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

fn preset_icon(raw: &Value) -> Option<Value> {
    let preset = raw["preset"].as_str()?;
    (raw["kind"] == "preset"
        && matches!(
            preset,
            "openai"
                | "anthropic"
                | "google"
                | "azure"
                | "aws"
                | "xai"
                | "deepseek"
                | "meta"
                | "mistral"
                | "qwen"
                | "moonshot"
                | "cohere"
                | "openrouter"
                | "ollama"
                | "zai"
        ))
    .then(|| serde_json::json!({"kind": "preset", "preset": preset}))
}
