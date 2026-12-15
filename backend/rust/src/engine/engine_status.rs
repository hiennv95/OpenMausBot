use super::startup_catalog::read_provider_json;
use serde::Serialize;
use serde_json::{Map, Value};
use std::{collections::HashMap, fs::File};

#[derive(Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SavedSnapshot(Map<String, Value>);

/// Restores display snapshots for matching live targets. Saved status cannot authorize execution.
pub fn read<'a>(
    root: &File,
    target: impl Fn(&str) -> Option<(&'a str, Option<&'a str>)>,
) -> Vec<(String, SavedSnapshot)> {
    let Ok(Some(mut document)) = read_provider_json(root, "engine-status.json") else {
        return Vec::new();
    };
    let Some(Value::Array(rows)) = document.get_mut("engines").map(Value::take) else {
        return Vec::new();
    };
    let accepted = rows.iter().filter_map(|row| {
        let id = row["instanceId"].as_str()?;
        let (driver, cli) = target(id)?;
        let saved_cli = &row["cli"];
        let matches_cli = match cli {
            Some(cli) => saved_cli == cli,
            None => saved_cli.is_null(),
        };
        if row["driverKind"] != driver || !matches_cli {
            return None;
        }
        Some((id, snapshot(&row["snapshot"])?))
    });
    let mut positions = HashMap::new();
    let mut snapshots: Vec<(String, SavedSnapshot)> = Vec::new();
    for (id, status) in accepted {
        let position = *positions.entry(id).or_insert(snapshots.len());
        if let Some(row) = snapshots.get_mut(position) {
            row.1 = status;
        } else {
            snapshots.push((id.to_owned(), status));
        }
    }
    snapshots
}

fn fields(value: &Value, keys: &[&str], valid: fn(&Value) -> bool) -> Map<String, Value> {
    keys.iter()
        .filter_map(|&key| {
            let field = value.get(key).filter(|field| valid(field))?;
            Some((key.to_owned(), field.clone()))
        })
        .collect()
}

fn reason_code(raw: &Value) -> Option<Value> {
    let code = raw["code"].as_str()?;
    if !matches!(
        code,
        "cli-not-installed-recheck"
            | "cli-not-found"
            | "cli-not-executable-recheck"
            | "cli-outside-box-mounts"
            | "cli-version-timeout"
            | "cli-version-check-failed"
            | "cli-version-empty"
            | "cli-version-empty-recheck"
            | "cli-version-permission"
            | "cli-version-slow"
            | "cli-version-no-report"
            | "cli-not-engine"
            | "cli-test-output-limit"
            | "cli-test-exit-error"
    ) {
        return None;
    }
    let raw_params = &raw["params"];
    let mut params = fields(
        raw_params,
        &["cli", "engineName", "exitCode", "detail"],
        Value::is_string,
    );
    params.extend(fields(
        raw_params,
        &["seconds", "kilobytes"],
        Value::is_number,
    ));
    Some(serde_json::json!({ "code": code, "params": params }))
}

fn snapshot(raw: &Value) -> Option<SavedSnapshot> {
    let state = raw["state"].as_str()?;
    if !matches!(state, "available" | "unavailable") {
        return None;
    }
    let mut saved = fields(
        raw,
        &["state", "reason", "authenticationUnavailableReason"],
        Value::is_string,
    );
    saved.extend(fields(
        raw,
        &["authenticated", "chatgptPlan", "freeFallback"],
        Value::is_boolean,
    ));
    saved.extend(fields(raw, &["version"], |v| v.is_string() || v.is_null()));
    saved.extend(fields(raw, &["paidPlanRequired"], sign_in_method));
    saved.extend(fields(raw, &["billing"], |v| {
        matches!(v.as_str(), Some("metered" | "subscription"))
    }));
    let state_flag = if state == "available" {
        "unverified"
    } else {
        "busy"
    };
    saved.extend(fields(raw, &[state_flag], |v| v == true));
    if let Some(reason) = reason_code(&raw["reasonCode"]) {
        saved.insert("reasonCode".into(), reason);
    }
    let account = &raw["account"];
    if account.is_object() || account.is_array() {
        let mut identity = fields(account, &["email", "organization"], Value::is_string);
        identity.extend(fields(account, &["method"], sign_in_method));
        saved.insert("account".into(), Value::Object(identity));
    }
    for (kind, keys) in [
        ("update", &["title", "message", "command"][..]),
        ("warning", &["title", "message"][..]),
    ] {
        let body = &raw[kind];
        let mut detail = fields(body, keys, Value::is_string);
        if detail.len() == keys.len() {
            if kind == "update" && body["serverInstall"] == false {
                detail.insert("serverInstall".into(), Value::Bool(false));
            }
            saved.insert(kind.into(), Value::Object(detail));
        }
    }
    Some(SavedSnapshot(saved))
}

fn sign_in_method(value: &Value) -> bool {
    matches!(value.as_str(), Some("login" | "api-key"))
}
