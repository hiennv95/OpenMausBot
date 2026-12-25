use crate::js_data::trim;
use crate::settings_credentials::setting;
use serde_json::{Map, Value, json};
use std::borrow::Cow;

pub(super) struct Connections<'a>([(&'static str, Option<Cow<'a, str>>); 5]);

impl<'a> Connections<'a> {
    pub(super) fn read(config: &'a Value, env: &impl Fn(&str) -> Option<String>) -> Self {
        let key = |section: &str, name, var| {
            setting(&config[section], name, var, env).filter(|secret| !trim(secret).is_empty())
        };
        Self([
            ("openai", key("openai", "key", "OMB_OPENAI_API_KEY")),
            (
                "gemini",
                key("tts", "geminiKey", "OMB_GEMINI_API_KEY")
                    .or_else(|| key("imageGen", "geminiKey", "OMB_GEMINI_IMAGE_KEY")),
            ),
            (
                "openrouter",
                key("openrouter", "key", "OMB_OPENROUTER_API_KEY"),
            ),
            ("xai", key("xai", "key", "XAI_API_KEY")),
            ("modelgo", key("modelgo", "key", "OMB_MODELGO_API_KEY")),
        ])
    }

    pub(super) fn key(&self, provider: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| *name == provider)
            .and_then(|(_, key)| key.as_deref().map(trim))
    }

    pub(super) fn status(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .map(|(name, secret)| ((*name).into(), json!(secret.is_some())))
                .collect::<Map<_, _>>(),
        )
    }
}

/// Whether any provider's media key is connected.
pub(super) fn any_connected(config: &Value, env: &impl Fn(&str) -> Option<String>) -> bool {
    Connections::read(config, env)
        .status()
        .as_object()
        .is_some_and(|all| all.values().any(|connected| connected == true))
}
