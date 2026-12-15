use super::{bounded_int, bounded_text, trim};
use crate::settings_credentials::{credential_configured, live_credentials, live_text, setting};
use serde_json::{Value, json};
use url::Url;

fn model_name(model: Option<&str>, custom: bool) -> bool {
    let model = model.unwrap_or_default();
    model.is_empty()
        || (model.len() <= 64
            && model.as_bytes()[0].is_ascii_alphanumeric()
            && model.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || b"_.-".contains(&byte)
                    || (custom && b":/".contains(&byte))
            }))
}

fn endpoint_ready(endpoint: Option<&str>, custom: bool) -> bool {
    let Some(url) = endpoint.and_then(|endpoint| Url::parse(endpoint).ok()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return false;
    }
    if custom {
        (url.scheme() == "https"
            || (url.scheme() == "http" && matches!(host, "127.0.0.1" | "localhost" | "[::1]")))
            && url.query().is_none_or(str::is_empty)
            && url.fragment().is_none_or(str::is_empty)
    } else {
        url.scheme() == "https"
            && [
                ".openai.azure.com",
                ".services.ai.azure.com",
                ".cognitiveservices.azure.com",
                ".openai.azure.us",
                ".openai.azure.cn",
                ".azure-api.net",
            ]
            .iter()
            .any(|suffix| host.ends_with(suffix) && host.len() > suffix.len())
    }
}

pub(super) fn status(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Value {
    let stored = &config["live"];
    let tts = &config["tts"];
    let resolved = live_credentials(config, env);
    let provider = if resolved.codex {
        "codex"
    } else {
        resolved.provider.as_ref()
    };
    let azure_deployment = live_text(
        stored,
        "azureDeployment",
        "OMB_AZURE_OPENAI_LIVE_DEPLOYMENT",
        64,
        env,
    );
    let custom_model = live_text(stored, "customModel", "OMB_CUSTOM_LIVE_MODEL", 64, env);
    let source = match provider {
        "codex" => None,
        "fish" => resolved.fish.as_ref().map(|_| "fishAudio"),
        "gemini" => {
            credential_configured(setting(tts, "geminiKey", "OMB_GEMINI_API_KEY", env).as_deref())
                .then_some("gemini")
        }
        "elevenlabs" => {
            let own_key = setting(tts, "key", "OMB_TTS_KEY", env);
            let included = env("OMB_CLOUD_VOICE_TOKEN");
            let included_url = env("OMB_CLOUD_VOICE_URL");
            own_key
                .as_deref()
                .map(trim)
                .filter(|key| !key.is_empty())
                .filter(|key| {
                    included.as_deref().map(trim) != Some(*key)
                        || included_url
                            .as_deref()
                            .is_none_or(|url| trim(url).trim_end_matches('/').is_empty())
                })
                .map(|_| "elevenlabs")
        }
        _ if resolved.live.is_some() => Some("live"),
        "openai" => credential_configured(
            setting(&config["openai"], "key", "OMB_OPENAI_API_KEY", env).as_deref(),
        )
        .then_some("openai"),
        _ => None,
    };
    let configured = provider == "codex"
        || (source.is_some()
            && match provider {
                "azure" => {
                    endpoint_ready(resolved.azure_endpoint.as_deref(), false)
                        && model_name(azure_deployment.as_deref(), false)
                }
                "custom" => {
                    endpoint_ready(resolved.custom_endpoint.as_deref(), true)
                        && model_name(custom_model.as_deref(), true)
                }
                _ => true,
            });
    let voice = bounded_text(&stored["voice"], 40)
        .filter(|value| value.bytes().all(|b| b.is_ascii_lowercase()))
        .unwrap_or_default();
    let gemini_voice = bounded_text(&stored["geminiVoice"], 40)
        .filter(|value| value.bytes().all(|b| b.is_ascii_alphabetic()));
    let gemini_model = bounded_text(&stored["geminiModel"], 80)
        .map(|value| value.strip_prefix("models/").unwrap_or(value))
        .filter(|value| {
            value
                .strip_prefix("models/")
                .unwrap_or(value)
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        });
    let mut status = json!({
        "configured": configured,
        "voice": voice,
        "readTypedReplies": stored["readTypedReplies"] != false,
        "idleMinutes": bounded_int(&stored["idleMinutes"], 1, 60).unwrap_or(5),
    });
    for (field, value) in [
        ("keySource", source),
        ("provider", (provider != "openai").then_some(provider)),
        ("azureEndpoint", resolved.azure_endpoint.as_deref()),
        ("azureDeployment", azure_deployment.as_deref()),
        ("customEndpoint", resolved.custom_endpoint.as_deref()),
        ("customModel", custom_model.as_deref()),
        ("geminiVoice", gemini_voice),
        ("geminiModel", gemini_model),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            status[field] = json!(value);
        }
    }
    for field in ["freeTalk", "standby"] {
        if stored[field] == true {
            status[field] = json!(true);
        }
    }
    let standby_idle = bounded_int(&stored["standbyIdleSeconds"], 5, 60);
    if stored["standby"] == true || standby_idle.is_some() {
        status["standbyIdleSeconds"] = json!(standby_idle.unwrap_or(15));
    }
    let caps = match provider {
        "gemini" => [200, 12_000, 60_000],
        "fish" | "elevenlabs" => [100, 4_000, 20_000],
        _ => [128, 6_000, 6_000],
    };
    for ((field, min, max), cap) in [
        ("historyMessages", 0, 200),
        ("historyMessageChars", 100, 12_000),
        ("historyTotalChars", 500, 60_000),
    ]
    .into_iter()
    .zip(caps)
    {
        if let Some(value) = bounded_int(&stored[field], min, max) {
            status[field] = json!(value.min(cap));
        }
    }
    status
}
