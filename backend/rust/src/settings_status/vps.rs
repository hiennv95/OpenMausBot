use super::bounded_int;
use crate::js_data::trim;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

const MAX_SERVERS: usize = 20;
static NON_PLAIN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").expect("VPS name pattern"));

fn ssh_alias(value: &Value) -> Option<&str> {
    let alias = value.as_str()?;
    let mut bytes = alias.bytes();
    (alias.len() <= 128
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')))
    .then_some(alias)
}

fn resource(value: Option<&Value>, min: u32, max: u32) -> Option<Option<u32>> {
    match value {
        Some(value) => bounded_int(value, min, max).map(Some),
        None => Some(None),
    }
}

fn server(value: &Value) -> Option<(&str, Value)> {
    let alias = ssh_alias(&value["sshAlias"])?;
    let name = trim(value["name"].as_str()?);
    if name.is_empty() || name.chars().take(61).count() > 60 || NON_PLAIN_TEXT.is_match(name) {
        return None;
    }
    let memory = resource(value.get("memoryGb"), 2, 128)?;
    let cpus = resource(value.get("cpus"), 1, 64)?;
    let mut row = json!({ "name": name, "sshAlias": alias });
    if let Some(memory) = memory {
        row["memoryGb"] = json!(memory);
    }
    if let Some(cpus) = cpus {
        row["cpus"] = json!(cpus);
    }
    Some((alias, row))
}

pub(super) fn status(config: &Value) -> Value {
    let default = &config["vps"];
    let alias = ssh_alias(&default["sshAlias"]).unwrap_or_default();
    let memory = bounded_int(&default["memoryGb"], 2, 128).unwrap_or(4);
    let cpus = bounded_int(&default["cpus"], 1, 64).unwrap_or(2);
    let mut seen = HashSet::new();
    let servers: Vec<_> = config["vpsServers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(server)
        .filter(|(alias, _)| seen.insert(*alias))
        .map(|(_, row)| row)
        .take(MAX_SERVERS)
        .collect();
    json!({
        "configured": !alias.is_empty(),
        "sshAlias": alias,
        "memoryGb": memory,
        "cpus": cpus,
        "servers": servers,
    })
}
