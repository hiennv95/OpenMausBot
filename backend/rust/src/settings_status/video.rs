use crate::js_data::trim;
use crate::settings_credentials::{credential_configured, setting};
use serde_json::{Value, json};

const PROVIDERS: [(&str, &str); 4] = [
    ("openrouter", "google/gemini-omni-1.2-flash"),
    ("gemini", "gemini-omni-1.2-flash"),
    ("xai", "grok-imagine-video-1.5"),
    ("modelgo", "veo-3.1-lite"),
];

pub(super) fn status(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Value {
    let has = |section: &str, field: &str, name: &str| {
        credential_configured(setting(&config[section], field, name, env).as_deref())
    };
    let connections = json!({
        "openai": has("openai", "key", "OMB_OPENAI_API_KEY"),
        "gemini": has("tts", "geminiKey", "OMB_GEMINI_API_KEY") ||
            has("imageGen", "geminiKey", "OMB_GEMINI_IMAGE_KEY"),
        "openrouter": has("openrouter", "key", "OMB_OPENROUTER_API_KEY"),
        "xai": has("xai", "key", "XAI_API_KEY"),
        "modelgo": has("modelgo", "key", "OMB_MODELGO_API_KEY"),
    });
    let video = &config["videoGen"];
    let chosen_provider = video["provider"]
        .as_str()
        .and_then(|saved| PROVIDERS.iter().find(|(id, _)| *id == saved));
    let chosen_model = video["model"]
        .as_str()
        .map(trim)
        .filter(|model| valid_model(model));
    let automatic = chosen_provider.is_none() && chosen_model.is_none();
    let (provider, default_model) = chosen_provider.unwrap_or_else(|| {
        if automatic {
            PROVIDERS
                .iter()
                .find(|(id, _)| connections[id] == true)
                .unwrap_or(&PROVIDERS[0])
        } else {
            &PROVIDERS[0]
        }
    });
    json!({
        "provider": provider,
        "model": chosen_model.unwrap_or(default_model),
        "ready": connections[provider],
        "auto": automatic,
        "connections": connections,
        "maxPerTurn": super::bounded_int(&video["maxPerTurn"], 1, 30).unwrap_or(12),
        "dailyUsd": video["dailyUsd"].as_f64().filter(|value| (1.0..=1000.0).contains(value)).unwrap_or(20.0),
    })
}

fn valid_model(model: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-');
    let name = |part: &str| {
        (1..=120).contains(&part.len()) && part.bytes().all(|byte| word(byte) || byte == b':')
    };
    match model.split_once('/') {
        Some((vendor, model)) => {
            (1..=80).contains(&vendor.len()) && vendor.bytes().all(word) && name(model)
        }
        None => name(model),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_connections_fall_back_without_exposing_keys() {
        let config = json!({
            "openrouter": {"key": "router-secret"},
            "imageGen": {"geminiKey": "image-secret"},
            "xai": {"key": "xai-secret"}
        });
        let view = status(&config, &|name| {
            (name == "OMB_OPENROUTER_API_KEY").then(String::new)
        });
        assert_eq!(view["provider"], "gemini");
        assert_eq!(view["model"], "gemini-omni-1.2-flash");
        assert_eq!(view["ready"], true);
        assert_eq!(view["connections"]["openrouter"], false);
        assert_eq!(view["auto"], true);
        assert!(!view.to_string().contains("-secret"));
    }

    #[test]
    fn video_provider_choice_uses_its_own_connection() {
        let config = json!({
            "openrouter": {"key": "router-secret"},
            "videoGen": {"provider": "modelgo", "model": " research/model:v2 ", "maxPerTurn": 31, "dailyUsd": 25.5}
        });
        let view = status(&config, &|_| None);
        assert_eq!(view["provider"], "modelgo");
        assert_eq!(view["model"], "research/model:v2");
        assert_eq!(view["ready"], false);
        assert_eq!(view["auto"], false);
        assert_eq!(view["maxPerTurn"], 12);
        assert_eq!(view["dailyUsd"], 25.5);
    }
}
