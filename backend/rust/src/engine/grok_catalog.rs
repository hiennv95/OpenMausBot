use super::claude_invocation::Entries;
use super::local_hosts::{Listing, merge};
use super::provider_view::bundled_engine_catalog;
use super::startup_catalog::ModelCatalog;
use crate::js_data::trim;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

/// `$GROK_HOME`, else `~/.grok`.
fn grok_home(env: &Entries<String>) -> Option<PathBuf> {
    let set = |name| env.get(name).filter(|value| !value.is_empty());
    set("GROK_HOME").map(PathBuf::from).or_else(|| {
        let home = set("HOME").or_else(|| set("USERPROFILE"))?;
        Some(PathBuf::from(home).join(".grok"))
    })
}

fn slug(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn unquote(raw: &str) -> String {
    let value = trim(raw);
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1].replace("\\\"", "\"")
    } else {
        value.to_owned()
    }
}

/// The bundled Grok models, those `config.toml` names under `[model.<id>]`, and its `[models] default`.
fn listing(env: &Entries<String>) -> Option<Listing> {
    let fixed = bundled_engine_catalog("grok")?;
    let mut catalog = Listing {
        default: fixed.default.clone(),
        options: fixed.options().to_vec(),
    };
    let Some(text) = grok_home(env)
        .and_then(|home| std::fs::read(home.join("config.toml")).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    else {
        return Some(catalog);
    };
    let mut seen: HashSet<String> = catalog
        .options
        .iter()
        .filter_map(|option| option["id"].as_str().map(str::to_owned))
        .collect();
    let mut configured_default = None;
    let mut current: Option<(String, Option<String>)> = None;
    let mut in_models = false;
    let mut flush = |current: &mut Option<(String, Option<String>)>, options: &mut Vec<_>| {
        let Some((id, name)) = current.take() else {
            return;
        };
        if !slug(&id) || !seen.insert(id.clone()) {
            return;
        }
        let label = name.unwrap_or_else(|| id.clone());
        let Value::Object(option) = json!({"id": id, "label": label, "custom": true}) else {
            unreachable!("a JSON object literal")
        };
        options.push(option);
    };
    for line in text.split('\n') {
        let stripped = trim(line.strip_suffix('\r').unwrap_or(line));
        if stripped == "[models]" {
            flush(&mut current, &mut catalog.options);
            in_models = true;
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix("[model.")
            .and_then(|inner| inner.strip_suffix(']'))
        {
            flush(&mut current, &mut catalog.options);
            in_models = false;
            let inner = if inner.len() >= 2 && inner.starts_with('"') && inner.ends_with('"') {
                &inner[1..inner.len() - 1]
            } else {
                inner
            };
            current = Some((inner.to_owned(), None));
            continue;
        }
        if stripped.starts_with('[') {
            flush(&mut current, &mut catalog.options);
            in_models = false;
            continue;
        }
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        let Some((key, value)) = stripped.split_once('=') else {
            continue;
        };
        let (key, value) = (trim(key), unquote(value));
        match current.as_mut() {
            Some((_, name)) if key == "name" && !value.is_empty() => *name = Some(value),
            None if in_models && key == "default" => configured_default = Some(value),
            _ => {}
        }
    }
    flush(&mut current, &mut catalog.options);
    let ids: HashSet<_> = catalog
        .options
        .iter()
        .filter_map(|option| option["id"].as_str())
        .collect();
    if let Some(configured) =
        configured_default.filter(|id| !id.is_empty() && ids.contains(id.as_str()))
    {
        catalog.default = configured;
    }
    Some(catalog)
}

/// Grok's models with those of the model servers on this computer.
pub async fn refresh(env: &Entries<String>) -> Option<ModelCatalog> {
    let merged = merge(listing(env)?, env).await;
    ModelCatalog::from_value(json!({"default": merged.default, "options": merged.options}))
}
