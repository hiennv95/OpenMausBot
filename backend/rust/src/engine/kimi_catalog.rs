use super::claude_invocation::Entries;
use super::local_hosts::{LOCAL_HOST_IDS, Listing, merge};
use super::provider_view::bundled_engine_catalog;
use super::startup_catalog::ModelCatalog;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

/// The folder kimi-code keeps its settings in.
fn data_root(env: &Entries<String>) -> Option<PathBuf> {
    let set = |name| env.get(name).filter(|value| !value.is_empty());
    set("KIMI_CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".kimi-code")))
}

fn slug(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

/// The bundled Kimi models and those `config.toml` names under `[model.<slug>]` or `[models.<slug>]`.
fn listing(env: &Entries<String>) -> Option<Listing> {
    let fixed = bundled_engine_catalog("kimi")?;
    let mut catalog = Listing {
        default: fixed.default.clone(),
        options: fixed.options().to_vec(),
    };
    let Some(text) = data_root(env)
        .and_then(|root| std::fs::read(root.join("config.toml")).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    else {
        return Some(catalog);
    };
    let mut seen: HashSet<String> = catalog
        .options
        .iter()
        .filter_map(|option| option["id"].as_str().map(str::to_owned))
        .collect();
    let mut current: Option<(String, Option<String>)> = None;
    let mut flush = |current: &mut Option<(String, Option<String>)>, options: &mut Vec<_>| {
        let Some((slug_id, name)) = current.take() else {
            return;
        };
        let alias = LOCAL_HOST_IDS
            .iter()
            .any(|host| slug_id.starts_with(&format!("{host}/")));
        if !slug(&slug_id) || alias || !seen.insert(slug_id.clone()) {
            return;
        }
        let label = name.unwrap_or_else(|| slug_id.clone());
        let Value::Object(option) = json!({"id": slug_id, "label": label, "custom": true}) else {
            unreachable!("a JSON object literal")
        };
        options.push(option);
    };
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let stripped = crate::js_data::trim(line);
        if (stripped.starts_with("[model.") || stripped.starts_with("[models."))
            && stripped.ends_with(']')
        {
            flush(&mut current, &mut catalog.options);
            let inner = stripped
                .strip_prefix("[models.")
                .or_else(|| stripped.strip_prefix("[model."))
                .unwrap_or_default();
            let inner = &inner[..inner.len() - 1];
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
            continue;
        }
        let Some((key, value)) = stripped.split_once('=') else {
            continue;
        };
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        let value = crate::js_data::trim(value);
        let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            &value[1..value.len() - 1]
        } else {
            value
        };
        if let Some((_, name)) = current.as_mut()
            && matches!(crate::js_data::trim(key), "name" | "label")
            && !value.is_empty()
        {
            *name = Some(value.to_owned());
        }
    }
    flush(&mut current, &mut catalog.options);
    Some(catalog)
}

/// Kimi's models with those of the model servers on this computer.
pub async fn refresh(env: &Entries<String>) -> Option<ModelCatalog> {
    let merged = merge(listing(env)?, env).await;
    ModelCatalog::from_value(json!({"default": merged.default, "options": merged.options}))
}
