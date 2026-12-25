use super::media::Connections;
use crate::js_data::trim;
use crate::settings_credentials::setting;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

const MODELS: [(&str, &str); 7] = [
    ("openai", "gpt-image-2.6-flare"),
    ("gemini", "gemini-2.5-flash-image"),
    ("openrouter", "google/gemini-2.5-flash-image"),
    ("xai", "grok-imagine-image-2.0"),
    ("modelgo", "gpt-image-2"),
    ("higgsfield", "nano_banana_pro"),
    ("custom", ""),
];
const METADATA_IPV6: [Ipv6Addr; 2] = [
    Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254),
    Ipv6Addr::new(0xfdaa, 0, 0, 0, 0, 0, 0, 3),
];

pub(super) fn status(config: &Value, env: &impl Fn(&str) -> Option<String>) -> Value {
    let image = &config["imageGen"];
    let connections = Connections::read(config, env);
    let own = |name, var| setting(image, name, var, env).filter(|key| !trim(key).is_empty());
    let openai = own("key", "OMB_OPENAI_IMAGE_KEY");
    let gemini = own("geminiKey", "OMB_GEMINI_IMAGE_KEY");
    let custom = own("customApiKey", "OMB_CUSTOM_IMAGE_KEY");
    let key = |provider: &str| match provider {
        "openai" => openai
            .as_deref()
            .map(trim)
            .or_else(|| connections.key("openai")),
        "gemini" => gemini
            .as_deref()
            .map(trim)
            .or_else(|| connections.key("gemini")),
        "custom" => custom.as_deref().map(trim),
        _ => connections.key(provider),
    };
    let usable = |value: Option<&str>| {
        value
            .map(trim)
            .filter(|model| !model.is_empty() && model.encode_utf16().take(201).count() <= 200)
            .filter(|model| !model.contains(['\r', '\n', '\0']))
            .filter(|model| {
                !looks_like_key(model)
                    && !MODELS
                        .iter()
                        .any(|(provider, _)| key(provider) == Some(model))
            })
            .map(str::to_owned)
    };
    let custom_url = image["customUrl"]
        .as_str()
        .and_then(normalize_url)
        .unwrap_or_default();
    let custom_model = usable(image["customModel"].as_str());
    let slot = |provider: &'static str, default: &str, value: Option<&str>| {
        let model = usable(value)
            .or_else(|| {
                (provider == "custom")
                    .then(|| custom_model.clone())
                    .flatten()
            })
            .unwrap_or_else(|| default.to_owned());
        let configured = !model.is_empty()
            && if provider == "custom" {
                !custom_url.is_empty()
            } else {
                key(provider).is_some()
            };
        json!({"provider": provider, "model": model, "configured": configured})
    };
    let stored_slot = |name: &str| {
        let input = &image[name];
        MODELS
            .iter()
            .find(|(provider, _)| input["provider"] == *provider)
            .map(|(provider, default)| slot(provider, default, input["model"].as_str()))
    };
    let legacy = MODELS.iter().find(|(provider, _)| {
        matches!(*provider, "openai" | "xai" | "custom") && image["provider"] == *provider
    });
    let saved = stored_slot("primary");
    let automatic = saved.is_none() && legacy.is_none();
    let primary = saved.unwrap_or_else(|| {
        let (provider, default) = legacy.unwrap_or_else(|| {
            MODELS[..5]
                .iter()
                .find(|(provider, _)| key(provider).is_some())
                .unwrap_or(&MODELS[0])
        });
        slot(provider, default, None)
    });
    let fallback = stored_slot("fallback")
        .filter(|candidate| {
            candidate["provider"] != primary["provider"] || candidate["model"] != primary["model"]
        })
        .unwrap_or(Value::Null);
    let custom_model = [&primary, &fallback]
        .into_iter()
        .find(|entry| entry["provider"] == "custom")
        .and_then(|entry| entry["model"].as_str())
        .unwrap_or_default();
    let mut status = json!({
        "provider": primary["provider"], "configured": primary["configured"], "model": primary["model"],
        "primary": primary, "fallback": fallback, "ready": primary["configured"] == true || fallback["configured"] == true,
        "auto": automatic, "maxPerTurn": super::bounded_int(&image["maxPerTurn"], 1, 10).unwrap_or(4),
        "customUrl": custom_url, "customModel": custom_model,
        "openaiConfigured": openai.is_some(), "xaiConfigured": connections.key("xai").is_some(),
        "customKeyConfigured": custom.is_some(), "geminiConfigured": gemini.is_some(),
        "openrouterConfigured": connections.key("openrouter").is_some(), "connections": connections.status(),
    });
    if let Some(complexity @ ("low" | "medium" | "high")) = image["complexity"].as_str() {
        status["complexity"] = json!(complexity);
    }
    status
}

fn looks_like_key(model: &str) -> bool {
    ["sk-", "sk_", "xai-", "gsk_", "AIza"].iter().any(|prefix| {
        model.strip_prefix(prefix).is_some_and(|tail| {
            tail.len() >= 12
                && tail
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
    })
}

pub(super) fn provider_key(
    config: &Value,
    env: &impl Fn(&str) -> Option<String>,
    provider: &str,
) -> Option<String> {
    let image = &config["imageGen"];
    let own = |name, var| {
        setting(image, name, var, env)
            .filter(|key| !trim(key).is_empty())
            .map(|key| trim(&key).to_owned())
    };
    let connections = Connections::read(config, env);
    let connected = || connections.key(provider).map(str::to_owned);
    match provider {
        "openai" => own("key", "OMB_OPENAI_IMAGE_KEY").or_else(connected),
        "gemini" => own("geminiKey", "OMB_GEMINI_IMAGE_KEY").or_else(connected),
        "custom" => own("customApiKey", "OMB_CUSTOM_IMAGE_KEY"),
        _ => connected(),
    }
}

pub(super) fn custom_url(config: &Value) -> String {
    config["imageGen"]["customUrl"]
        .as_str()
        .and_then(normalize_url)
        .unwrap_or_default()
}

fn normalize_url(value: &str) -> Option<String> {
    let value = trim(value);
    if value.encode_utf16().take(2049).count() > 2048 {
        return None;
    }
    let mut url = Url::parse(value).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some_and(|part| !part.is_empty())
        || url.fragment().is_some_and(|part| !part.is_empty())
    {
        return None;
    }
    let local = match url.host()? {
        Host::Domain(host) => {
            matches!(
                host,
                "localhost" | "host.docker.internal" | "host.containers.internal"
            ) || host.ends_with(".localhost")
                || host.ends_with(".local")
        }
        Host::Ipv4(address) if !refused_ipv4(address) => {
            address.is_loopback() || address.is_private()
        }
        Host::Ipv6(address) if !refused_ipv6(address) => {
            address.is_loopback() || address.is_unique_local()
        }
        _ => return None,
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let path = path
        .strip_suffix("/images/generations")
        .unwrap_or(path)
        .to_owned();
    url.set_path(&path);
    Some(url.as_str().trim_end_matches('/').to_owned())
}

fn refused_ipv4(address: Ipv4Addr) -> bool {
    address.octets()[0] == 0
        || address.is_link_local()
        || address == Ipv4Addr::new(100, 100, 100, 200)
}

fn refused_ipv6(address: Ipv6Addr) -> bool {
    if address.is_unspecified()
        || address.is_unicast_link_local()
        || METADATA_IPV6.contains(&address)
    {
        return true;
    }
    let embedded = match address.segments() {
        [0, 0, 0, 0, 0, 0xffff, high, low]
        | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
        | [0x2002, high, low, ..] => Some(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low))),
        _ => None,
    };
    embedded.is_some_and(refused_ipv4)
}
