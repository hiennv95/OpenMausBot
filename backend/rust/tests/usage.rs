//! Usage summary, CSV and caps against pinned Node's recorded answers (`verification/usage-oracle.mjs`).

use omb_backend::usage::{Context, handle};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;

const GOLDEN: &str = include_str!("../../../verification/baselines/2026-12-24-e10-usage/node.json");
const BOTS: [&str; 3] = ["bot-a", "bot-b", "bot-c"];

#[test]
fn usage_routes_answer_like_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("usage")).unwrap();
    for (name, text) in golden["files"].as_object().unwrap() {
        fs::write(dir.path().join("usage").join(name), text.as_str().unwrap()).unwrap();
    }
    let now = golden["now"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    let env: HashMap<String, String> = golden["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
        .collect();
    let empty = HashMap::new();
    let exists = |id: &str| BOTS.contains(&id);
    let mut saved: Option<Value> = None;
    let mut failures = Vec::new();
    let mut saved_plain = None;
    for outcome in golden["outcomes"].as_array().unwrap() {
        let with_env = outcome["env"] == true;
        if with_env && saved_plain.is_none() {
            saved_plain = Some(saved.clone());
        }
        let path_and_query = outcome["path"].as_str().unwrap();
        let (path, query) = path_and_query
            .split_once('?')
            .unwrap_or((path_and_query, ""));
        let query: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let body = outcome["sent"]
            .as_str()
            .map(|sent| serde_json::from_str::<Value>(sent).unwrap());
        let context = Context {
            data_dir: dir.path(),
            saved: saved.clone(),
            env: if with_env { &env } else { &empty },
            now,
            bot_exists: &exists,
        };
        let reply = handle(
            &context,
            outcome["method"].as_str().unwrap(),
            path,
            &query,
            body.as_ref(),
        );
        if let Some(caps) = reply.caps {
            saved = Some(caps);
        }
        let got = match &reply.csv {
            Some((disposition, text)) => {
                json!({ "status": reply.status, "text": text, "disposition": disposition })
            }
            None => json!({ "status": reply.status, "answer": reply.body }),
        };
        let want = match outcome.get("text") {
            Some(text) => {
                json!({ "status": outcome["status"], "text": text, "disposition": outcome["headers"]["content-disposition"] })
            }
            None => json!({ "status": outcome["status"], "answer": outcome["answer"] }),
        };
        if got != want {
            failures.push(format!("{}:\n want {want}\n  got {got}", outcome["label"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(
        saved_plain.flatten(),
        Some(golden["saved"]["plain"].clone())
    );
    assert_eq!(saved, Some(golden["saved"]["env"].clone()));
}

#[test]
fn saved_caps_are_read_back_from_config_after_a_restart() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let saved = golden["saved"]["env"].clone();
    let config = json!({ "theme": "kept", "usageCaps": saved });
    assert_eq!(
        omb_backend::usage::saved_caps(&config),
        Some(golden["saved"]["env"].clone())
    );
    let out_of_shape = json!({ "usageCaps": { "server": { "dailyUsd": -1 } } });
    assert_eq!(omb_backend::usage::saved_caps(&out_of_shape), None);
}

#[test]
fn zone_names_are_the_ones_intl_gives() {
    let recorded: Value = serde_json::from_str(include_str!(
        "../../../verification/baselines/2026-12-24-e10-usage/time-zones.json"
    ))
    .unwrap();
    let mut failures = Vec::new();
    for (zone, want) in recorded["answers"].as_object().unwrap() {
        let got = omb_backend::usage::time_zone_name(zone).map(|(name, _)| name);
        if got.as_deref() != want.as_str() {
            failures.push(format!("{zone}: want {want} got {got:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
