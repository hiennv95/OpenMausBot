use super::settings_credentials::owner_credential_fields;
use serde_json::{Map, Value, json};

pub(crate) fn trim(value: &str) -> &str {
    value.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn bounded_text(value: &Value, max: usize) -> Option<&str> {
    let text = trim(value.as_str()?);
    (text.chars().take(max + 1).count() <= max).then_some(text)
}

fn bounded_int(value: &Value, min: u32, max: u32) -> Option<u32> {
    let value = bounded_number(value, min, max)?;
    (value.fract() == 0.0).then_some(value as u32)
}

fn bounded_number(value: &Value, min: u32, max: u32) -> Option<f64> {
    let value = value.as_f64()?;
    (f64::from(min)..=f64::from(max))
        .contains(&value)
        .then_some(value)
}

fn onboarding(config: &Value) -> Value {
    let hints: Vec<_> = config["hintsSeen"]
        .as_array()
        .filter(|hints| hints.len() <= 100)
        .into_iter()
        .flatten()
        .filter_map(|hint| bounded_text(hint, 60).filter(|text| !text.is_empty()))
        .collect();
    let mut result = json!({
        "completedAt": bounded_text(&config["completedAt"], 40).unwrap_or_default(),
        "version": bounded_int(&config["version"], 0, 1_000).unwrap_or_default(),
        "reelSeen": config["reelSeen"] == true,
        "hintsSeen": hints,
    });
    if let Some(first) = bounded_text(&config["firstTurnAt"], 40).filter(|text| !text.is_empty()) {
        result["firstTurnAt"] = json!(first);
    }
    result
}

/// Owner settings fields derived from the standalone workspace config and credential environment.
pub fn owner_settings_fields(
    config: &Value,
    env: impl Fn(&str) -> Option<String>,
) -> Map<String, Value> {
    let budgets = &config["budgets"];
    let mut budget = Map::new();
    if bounded_number(&budgets["monthlyUsd"], 0, 1_000_000).is_some() {
        budget.insert("monthlyUsd".into(), budgets["monthlyUsd"].clone());
    }
    if let Some(percent) = bounded_int(&budgets["warnAtPercent"], 1, 100) {
        budget.insert("warnAtPercent".into(), json!(percent));
    }
    let keep_warm = &config["cacheKeepWarm"];
    let rules = config["everyBotRules"]
        .as_str()
        .filter(|rules| rules.chars().take(24_001).count() <= 24_000)
        .unwrap_or_default();
    let mut fields = owner_credential_fields(config, env);
    fields.extend([
        ("budgets".into(), Value::Object(budget)),
        ("computerName".into(), json!(bounded_text(&config["computerName"], 63).unwrap_or_default())),
        ("language".into(), json!(config["language"].as_str().unwrap_or_default())),
        ("everyBotRules".into(), json!(rules)),
        ("rooms".into(), json!({
            "turnTimeoutMinutes": bounded_int(&config["rooms"]["turnTimeoutMinutes"], 1, 1_440).unwrap_or(5),
        })),
        ("mcp".into(), json!({
            "callTimeoutMinutes": bounded_int(&config["mcp"]["callTimeoutMinutes"], 1, 60).unwrap_or(10),
        })),
        ("cacheKeepWarm".into(), json!({
            "enabled": keep_warm["enabled"] == true,
            "windowMinutes": if keep_warm["enabled"].is_boolean() {
                bounded_int(&keep_warm["windowMinutes"], 15, 1_440).unwrap_or(180)
            } else {
                180
            },
        })),
        ("onboarding".into(), onboarding(&config["onboarding"])),
    ]);
    fields
}
