use super::claude_invocation::Entries;
use super::local_hosts::{Listing, host_base_url, merge, pick_host};
use super::startup_catalog::ModelCatalog;
use crate::{js_data, json_input};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

const PROTOCOLS: [&str; 5] = [
    "openai",
    "anthropic",
    "gemini",
    "vertex-ai",
    "qwen-subscription",
];

struct Route {
    id: String,
    model: String,
    label: String,
    provider: String,
    protocol: String,
    base_url: Option<String>,
    env_key: Option<String>,
}

/// Qwen's settings name a model it cannot tell apart or reach; Node refuses the whole list then.
struct Unreadable;

fn settings_path(env: &Entries<String>) -> Option<PathBuf> {
    let home = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| env.get(name).filter(|home| !home.is_empty()))?;
    Some(PathBuf::from(home).join(".qwen/settings.json"))
}

fn routes(env: &Entries<String>) -> Result<Vec<Route>, Unreadable> {
    let Some(settings) = settings_path(env)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| json_input::from_slice::<Value>(&bytes).ok())
    else {
        return Ok(Vec::new());
    };
    let Some(providers) = settings["modelProviders"].as_object() else {
        return Ok(Vec::new());
    };
    let mappings = settings["providerProtocol"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut routes = Vec::new();
    let mut seen = HashSet::new();
    for (provider, rows) in providers {
        let protocol = mappings
            .get(provider)
            .cloned()
            .unwrap_or_else(|| json!(provider));
        let (Some(protocol), Some(rows)) = (protocol.as_str(), rows.as_array()) else {
            continue;
        };
        if !PROTOCOLS.contains(&protocol) {
            continue;
        }
        for row in rows {
            let Some(model) = row["id"].as_str() else {
                continue;
            };
            if js_data::trim(model).is_empty()
                || (row.get("baseUrl").is_some_and(|url| !url.is_string()))
            {
                continue;
            }
            let base_url = row["baseUrl"]
                .as_str()
                .filter(|url| !url.is_empty())
                .map(str::to_owned);
            if let Some(url) = &base_url
                && url::Url::parse(url).is_err()
            {
                return Err(Unreadable);
            }
            if !seen.insert(json!([protocol, model, base_url]).to_string()) {
                continue;
            }
            if ["imageOnly", "voiceOnly", "fastOnly"]
                .iter()
                .any(|key| row[*key] == true)
            {
                continue;
            }
            routes.push(Route {
                id: format!("{model}({protocol})"),
                model: model.to_owned(),
                label: row["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(model)
                    .to_owned(),
                provider: provider.clone(),
                protocol: protocol.to_owned(),
                base_url,
                env_key: row["envKey"].as_str().map(str::to_owned),
            });
        }
    }
    // Qwen's ACP route identity, from QwenLM/qwen-code acpModelUtils.ts (Copyright 2025 Qwen Team, Apache-2.0).
    // Security: the id never carries an endpoint's credentials or an env key's value.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for route in &routes {
        *counts.entry(route.id.clone()).or_default() += 1;
    }
    for route in &mut routes {
        if counts[&route.id] == 1 {
            continue;
        }
        let endpoint = route
            .base_url
            .clone()
            .or_else(|| {
                (route.protocol == "openai").then(|| "https://api.openai.com/v1".to_owned())
            })
            .unwrap_or_default();
        let public = if endpoint.is_empty() {
            None
        } else {
            let mut url = url::Url::parse(&endpoint).map_err(|_| Unreadable)?;
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            Some(url.to_string())
        };
        let identity = json!([
            route.id,
            route.label,
            route.env_key,
            route.base_url.is_none(),
            public
        ]);
        let digest = Sha256::digest(identity.to_string());
        route.id = format!("qwen-route:v1:{}", &URL_SAFE_NO_PAD.encode(digest)[..16]);
    }
    let ids: HashSet<_> = routes.iter().map(|route| &route.id).collect();
    if ids.len() != routes.len() {
        return Err(Unreadable);
    }
    Ok(routes)
}

fn listing(routes: &[Route]) -> Listing {
    let options: Vec<Map<String, Value>> = routes
        .iter()
        .map(|route| {
            let redundant = route
                .label
                .to_lowercase()
                .ends_with(&route.model.to_lowercase());
            let label = if redundant {
                route.model.clone()
            } else {
                format!("{} — {}", route.model, route.label)
            };
            let Value::Object(option) = json!({
                "id": route.id, "label": label, "custom": true, "provider": route.provider,
            }) else {
                unreachable!("a JSON object literal")
            };
            option
        })
        .collect();
    Listing {
        default: options
            .first()
            .and_then(|option| option["id"].as_str())
            .unwrap_or_default()
            .to_owned(),
        options,
    }
}

/// Qwen's configured models, a model a local server serves standing in for Qwen's own route to it.
/// `None` when Qwen's settings cannot be read as a list.
pub async fn refresh(env: &Entries<String>) -> Option<ModelCatalog> {
    let configured = routes(env).ok()?;
    let mut catalog = merge(listing(&configured), env).await;
    let routes = routes(env).ok()?;
    let mut replaced = HashMap::new();
    for option in &catalog.options {
        let Some(id) = option["id"].as_str() else {
            continue;
        };
        let Some((host, model)) = pick_host(id) else {
            continue;
        };
        for route in &routes {
            if route.protocol == "openai"
                && route.model == model
                && route.base_url.as_deref() == host_base_url(host).as_deref()
            {
                replaced.insert(route.id.clone(), id.to_owned());
            }
        }
    }
    catalog
        .options
        .retain(|option| !replaced.contains_key(option["id"].as_str().unwrap_or_default()));
    let preferred = replaced
        .get(&catalog.default)
        .cloned()
        .unwrap_or(catalog.default);
    let default = if catalog
        .options
        .iter()
        .any(|option| option["id"] == preferred)
    {
        preferred
    } else {
        catalog
            .options
            .first()
            .and_then(|option| option["id"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    ModelCatalog::from_value(json!({"default": default, "options": catalog.options}))
}
