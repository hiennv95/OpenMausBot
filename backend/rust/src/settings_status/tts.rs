use super::{bounded_int, bounded_text};
use crate::js_data::trim;
use serde_json::{Map, Value, json};
use url::Url;

const PROVIDERS: &[&str] = &[
    "elevenlabs",
    "fish",
    "system",
    "chatterbox",
    "xai",
    "gemini",
    "openai",
    "deepseek",
    "cartesia",
];

const GEMINI_VOICES: &[&str] = &[
    "Zephyr",
    "Puck",
    "Charon",
    "Kore",
    "Fenrir",
    "Leda",
    "Orus",
    "Aoede",
    "Callirrhoe",
    "Autonoe",
    "Enceladus",
    "Iapetus",
    "Umbriel",
    "Algieba",
    "Despina",
    "Erinome",
    "Algenib",
    "Rasalgethi",
    "Laomedeia",
    "Achernar",
    "Alnilam",
    "Schedar",
    "Gacrux",
    "Pulcherrima",
    "Achird",
    "Zubenelgenubi",
    "Vindemiatrix",
    "Sadachbia",
    "Sadaltager",
    "Sulafat",
];

pub(super) fn status(config: &Value, desktop: bool) -> Value {
    let tts = &config["tts"];
    let windows_default = cfg!(target_os = "windows") && desktop;
    let own_elevenlabs = configured(&tts["key"]);
    let provider = tts["provider"]
        .as_str()
        .filter(|provider| PROVIDERS.contains(provider))
        .unwrap_or(if windows_default && !own_elevenlabs {
            "system"
        } else {
            "elevenlabs"
        });
    let voice = tts["voice"].as_str().unwrap_or_default();
    let base_url = bounded_text(&tts["baseUrl"], 2048)
        .filter(|url| public_endpoint(url))
        .unwrap_or_default();
    let saved_model = tts["model"].as_str().unwrap_or_default();
    let model = match provider {
        "gemini" if saved_model.is_empty() => "gemini-3.8-flash-lite-tts",
        "gemini" | "chatterbox" => saved_model,
        _ => "",
    };
    let configured = match provider {
        "gemini" => configured(&tts["geminiKey"]) || configured(&config["imageGen"]["geminiKey"]),
        "cartesia" => configured(&tts["cartesiaKey"]),
        "openai" | "deepseek" | "xai" => configured(&config[provider]["key"]),
        "system" => cfg!(any(target_os = "macos", target_os = "windows")),
        "chatterbox" => !base_url.is_empty(),
        "fish" => configured(&tts["fishKey"]),
        _ => own_elevenlabs,
    };
    let ready = configured
        && match provider {
            "gemini" => GEMINI_VOICES.contains(&voice),
            "deepseek" => matches!(voice, "stella" | "tide"),
            "system" => windows_default || !voice.is_empty(),
            _ => !voice.is_empty(),
        };
    let mut out = json!({"configured": configured, "ready": ready, "voice": voice,
        "provider": provider, "baseUrl": base_url, "model": model});
    if provider == "fish" {
        let fish_model = tts["fishModel"]
            .as_str()
            .filter(|model| {
                matches!(
                    *model,
                    "s2.1-pro" | "s3-pro-free" | "s2.1-pro-free" | "drama-3"
                )
            })
            .unwrap_or("s2.1-pro");
        out["fishModel"] = json!(fish_model);
        if let Some(config) = tts["fishSynthesis"].as_object() {
            let mut synthesis = Map::new();
            for (key, min, max) in [
                ("temperature", 0.0, 1.0),
                ("topP", 0.0, 1.0),
                ("speed", 0.5, 2.0),
            ] {
                if let Some(value) = config.get(key).filter(|value| {
                    value
                        .as_f64()
                        .is_some_and(|number| (min..=max).contains(&number))
                }) {
                    synthesis.insert(key.into(), value.clone());
                }
            }
            if let Some(rate) = config
                .get("mp3Bitrate")
                .filter(|value| matches!(value.as_f64(), Some(64.0 | 128.0)))
            {
                synthesis.insert("mp3Bitrate".into(), rate.clone());
            }
            out["fishSynthesis"] = Value::Object(synthesis);
        }
    }
    if tts["everyReply"] == true {
        out["everyReply"] = json!(true);
    }
    if tts["playbackRate"]
        .as_f64()
        .is_some_and(|rate| [0.75, 1.0, 1.25, 1.5, 1.75, 2.0].contains(&rate))
    {
        out["playbackRate"] = tts["playbackRate"].clone();
    }
    if let Some(pause) = bounded_int(&tts["callPauseMs"], 500, 5000) {
        out["callPauseMs"] = json!(pause);
    }
    if tts["hearWith"] == "elevenlabs" {
        out["hearWith"] = json!("elevenlabs");
    }
    if let Some(language) = tts["hearLanguage"].as_str().map(trim).filter(|language| {
        (2..=3).contains(&language.len()) && language.bytes().all(|ch| ch.is_ascii_alphabetic())
    }) {
        out["hearLanguage"] = json!(language.to_ascii_lowercase());
    }
    out
}

fn configured(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !trim(value).is_empty())
}

fn public_endpoint(endpoint: &str) -> bool {
    let Some((scheme, _)) = endpoint.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && Url::parse(endpoint).is_ok_and(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}
