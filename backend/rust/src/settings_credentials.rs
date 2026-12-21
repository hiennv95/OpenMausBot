use crate::js_data::trim;
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use url::Url;

const PROVIDERS: &[(&str, &str, &str)] = &[
    ("xai", "key", "XAI_API_KEY"),
    ("mistral", "key", "MISTRAL_API_KEY"),
    ("minimax", "key", "OMB_MINIMAX_API_KEY"),
    ("cerebras", "key", "CEREBRAS_API_KEY"),
    ("groq", "key", "OMB_GROQ_API_KEY"),
    ("greenference", "key", "OMB_GREENFERENCE_API_KEY"),
    ("modelgo", "key", "OMB_MODELGO_API_KEY"),
    ("meta", "key", "OMB_META_API_KEY"),
    ("deepseek", "key", "OMB_DEEPSEEK_API_KEY"),
    ("treg", "key", "OMB_TREG_KEY"),
    ("postiz", "key", "OMB_POSTIZ_API_KEY"),
    ("anthropic", "key", "OMB_ANTHROPIC_API_KEY"),
    ("openai", "key", "OMB_OPENAI_API_KEY"),
    ("openrouter", "key", "OMB_OPENROUTER_API_KEY"),
    ("openaiCompat", "key", "OPENAI_COMPAT_API_KEY"),
    ("opencodeGo", "apiKey", "OPENCODE_API_KEY"),
    ("hindsight", "key", "OMB_HINDSIGHT_API_KEY"),
    ("composio", "apiKey", "COMPOSIO_API_KEY"),
    ("box", "token", "BOX_TOKEN"),
];

const SAVED_KEYS: &[(&str, &str, &str, &str)] = &[
    ("ttsKey", "tts", "key", "OMB_TTS_KEY"),
    ("geminiTtsKey", "tts", "geminiKey", "OMB_GEMINI_API_KEY"),
    (
        "cartesiaTtsKey",
        "tts",
        "cartesiaKey",
        "OMB_CARTESIA_API_KEY",
    ),
    ("jevApiKey", "decider", "key", "OMB_JEV_API_KEY"),
    (
        "openrouterDeciderKey",
        "decider",
        "openrouterKey",
        "OMB_OPENROUTER_DECIDER_KEY",
    ),
    (
        "workersAiToken",
        "decider",
        "workersAiToken",
        "OMB_WORKERS_AI_TOKEN",
    ),
    (
        "customDeciderKey",
        "decider",
        "customKey",
        "OMB_CUSTOM_DECIDER_KEY",
    ),
    (
        "openaiImageApiKey",
        "imageGen",
        "key",
        "OMB_OPENAI_IMAGE_KEY",
    ),
    (
        "customImageApiKey",
        "imageGen",
        "customApiKey",
        "OMB_CUSTOM_IMAGE_KEY",
    ),
    (
        "geminiImageApiKey",
        "imageGen",
        "geminiKey",
        "OMB_GEMINI_IMAGE_KEY",
    ),
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyStatus<'a> {
    configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last4: Option<&'a str>,
}

impl<'a> KeyStatus<'a> {
    fn new(secret: Option<&'a str>) -> Self {
        let value = secret.map(trim).unwrap_or_default();
        Self {
            configured: !value.is_empty(),
            last4: if value.encode_utf16().take(12).count() == 12 {
                let mut units = 0;
                value.char_indices().rev().find_map(|(index, character)| {
                    units += character.len_utf16();
                    (units == 4).then(|| &value[index..])
                })
            } else {
                None
            },
        }
    }
}

pub fn credential_configured(secret: Option<&str>) -> bool {
    secret.is_some_and(|value| !trim(value).is_empty())
}

pub(crate) fn setting<'a>(
    config: &'a Value,
    field: &str,
    override_name: &str,
    env: &impl Fn(&str) -> Option<String>,
) -> Option<Cow<'a, str>> {
    env(override_name)
        .map(Cow::Owned)
        .or_else(|| config[field].as_str().map(Cow::Borrowed))
}

fn live_target(provider: &str, endpoint: Option<&str>) -> Option<String> {
    if !matches!(provider, "azure" | "custom") {
        return Some("openai".into());
    }
    let parsed = Url::parse(trim(endpoint?)).ok()?;
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(
        match parsed.port() {
            Some(port) => format!("{provider}:{host}:{port}"),
            None => format!("{provider}:{host}"),
        }
        .to_ascii_lowercase(),
    )
}

pub(crate) struct LiveCredentials<'a> {
    pub(crate) provider: Cow<'a, str>,
    pub(crate) codex: bool,
    pub(crate) azure_endpoint: Option<Cow<'a, str>>,
    pub(crate) custom_endpoint: Option<Cow<'a, str>>,
    pub(crate) live: Option<Cow<'a, str>>,
    pub(crate) fish: Option<Cow<'a, str>>,
}

pub(crate) fn live_text<'a>(
    live: &'a Value,
    field: &str,
    override_name: &str,
    max: usize,
    env: &impl Fn(&str) -> Option<String>,
) -> Option<Cow<'a, str>> {
    env(override_name)
        .map(|value| Cow::Owned(trim(&value).to_owned()))
        .or_else(|| {
            live[field]
                .as_str()
                .map(trim)
                .filter(|value| value.chars().take(max + 1).count() <= max)
                .map(Cow::Borrowed)
        })
}

pub(crate) fn live_credentials<'a>(
    config: &'a Value,
    env: &impl Fn(&str) -> Option<String>,
) -> LiveCredentials<'a> {
    let live = &config["live"];
    let saved_key = live["key"].as_str().map(trim).filter(|key| !key.is_empty());
    let env_key = env("OMB_OPENAI_LIVE_KEY");
    let mut key_for = live["keyFor"]
        .as_str()
        .filter(|key| key.chars().take(301).count() <= 300)
        .map(str::to_owned);
    if let (Some(saved), Some(replacement)) = (saved_key, env_key.as_deref())
        && saved != trim(replacement)
    {
        key_for = None;
    }

    let env_provider = env("OMB_LIVE_PROVIDER").map(|name| trim(&name).to_ascii_lowercase());
    let valid_provider = |name: &str| {
        matches!(
            name,
            "azure" | "custom" | "openai" | "fish" | "gemini" | "elevenlabs"
        )
    };
    let operator_provider = env_provider.as_deref().filter(|name| valid_provider(name));
    let codex = env_provider.as_deref() == Some("codex")
        || (operator_provider.is_none() && live["useCodex"] == true);
    let provider = operator_provider
        .map(|name| Cow::Owned(name.to_owned()))
        .unwrap_or_else(|| {
            Cow::Borrowed(
                live["provider"]
                    .as_str()
                    .filter(|name| valid_provider(name))
                    .unwrap_or("openai"),
            )
        });
    let azure_endpoint = live_text(
        live,
        "azureEndpoint",
        "OMB_AZURE_OPENAI_LIVE_ENDPOINT",
        300,
        env,
    );
    let custom_endpoint = live_text(live, "customEndpoint", "OMB_CUSTOM_LIVE_ENDPOINT", 300, env);
    let (endpoint, endpoint_var) = match provider.as_ref() {
        "azure" => (azure_endpoint.as_deref(), "OMB_AZURE_OPENAI_LIVE_ENDPOINT"),
        "custom" => (custom_endpoint.as_deref(), "OMB_CUSTOM_LIVE_ENDPOINT"),
        _ => (None, ""),
    };
    let target = live_target(&provider, endpoint);
    if key_for.is_none()
        && operator_provider == Some(provider.as_ref())
        && !endpoint_var.is_empty()
        && env_key.as_deref().is_some_and(|key| !trim(key).is_empty())
        && env(endpoint_var)
            .as_deref()
            .is_some_and(|endpoint| !trim(endpoint).is_empty())
    {
        key_for = Some(target.clone().unwrap_or_else(|| "nowhere".into()));
    }
    let key = match env_key {
        Some(value) => credential_configured(Some(&value)).then_some(Cow::Owned(value)),
        None => saved_key.map(Cow::Borrowed),
    };
    let live_key = key
        .as_ref()
        .filter(|_| target.as_deref() == Some(key_for.as_deref().unwrap_or("openai")))
        .cloned();
    let fish = setting(&config["tts"], "fishKey", "OMB_FISH_AUDIO_API_KEY", env)
        .filter(|value| credential_configured(Some(value)))
        .or_else(|| key.filter(|_| key_for.as_deref() == Some("fish")));
    LiveCredentials {
        provider,
        codex,
        azure_endpoint,
        custom_endpoint,
        live: live_key,
        fish,
    }
}

/// Credential fields for the owner settings status. The returned values contain only presence flags and display hints.
pub fn owner_credential_fields(
    config: &Value,
    env: impl Fn(&str) -> Option<String>,
) -> Map<String, Value> {
    let status = |section: &str, field, name| {
        let key = setting(&config[section], field, name, &env);
        serde_json::to_value(KeyStatus::new(key.as_deref())).expect("serializable key status")
    };
    let mut fields: Map<_, _> = PROVIDERS
        .iter()
        .map(|&(section, field, name)| (section.into(), status(section, field, name)))
        .collect();
    let mut nested: Map<_, _> = SAVED_KEYS
        .iter()
        .map(|&(wire, section, field, name)| (wire.into(), status(section, field, name)))
        .collect();
    let live = live_credentials(config, &env);
    nested.insert(
        "fishAudioKey".into(),
        serde_json::to_value(KeyStatus::new(live.fish.as_deref()))
            .expect("serializable key status"),
    );
    nested.insert(
        "openaiLiveKey".into(),
        serde_json::to_value(KeyStatus::new(live.live.as_deref()))
            .expect("serializable key status"),
    );
    fields.insert("savedKeys".into(), Value::Object(nested));
    fields
}
