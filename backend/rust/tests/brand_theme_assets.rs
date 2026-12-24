//! `brand.json` notices and theme files against pinned Node's recorded answers
//! (`verification/brand-theme-assets-oracle.mjs`).

use base64::Engine;
use omb_backend::themes::{Themes, asset_type, handle};
use serde_json::{Value, json};
use std::fs;

const GOLDEN: &str =
    include_str!("../../../verification/baselines/2026-12-24-e1-e8/brand-theme-assets.json");

#[test]
fn brand_notices_match_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (index, case) in golden["brands"].as_array().unwrap().iter().enumerate() {
        let file = dir.path().join(format!("brand-{index}.json"));
        if let Some(content) = case["content"].as_str() {
            fs::write(&file, content).unwrap();
        }
        let shown = file.display().to_string();
        let got: Value = serde_json::from_str(
            &omb_backend::brand::brand_status(&file)
                .to_string()
                .replace(&shown, "<file>"),
        )
        .unwrap();
        assert_eq!(got, case["status"], "{}", case["label"]);
    }
}

#[test]
fn theme_files_import_export_and_serve_like_pinned_node() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let themes = Themes::new(dir.path(), "owner");
    let mut failures = Vec::new();
    for outcome in golden["outcomes"].as_array().unwrap() {
        let path = outcome["path"].as_str().unwrap();
        let method = outcome["method"].as_str().unwrap();
        let got = if let Some(rest) = path.strip_prefix("/api/theme-assets/") {
            let (id, name) = rest.split_once('/').unwrap();
            match themes.asset(id, name) {
                Some((file, kind, bytes, _)) => {
                    let body = if method == "HEAD" {
                        Vec::new()
                    } else {
                        fs::read(file).unwrap()
                    };
                    json!({ "status": 200, "type": kind, "length": bytes.to_string(),
                        "answer": { "base64": base64::engine::general_purpose::STANDARD.encode(body) } })
                }
                None => json!({ "status": 404, "type": "application/json", "length": null,
                    "answer": { "error": "No such theme file." } }),
            }
        } else {
            let body = outcome["sent"]
                .as_str()
                .map_or(Value::Null, |sent| serde_json::from_str(sent).unwrap());
            let reply = handle(&themes, method, path, &body).unwrap();
            json!({ "status": reply.status, "type": "application/json", "length": null, "answer": reply.body })
        };
        let length = if got["type"] == "application/json" {
            Value::Null
        } else {
            outcome["headers"]["content-length"].clone()
        };
        let want = json!({ "status": outcome["status"], "type": outcome["headers"]["content-type"],
            "length": length, "answer": outcome["answer"] });
        if got != want {
            failures.push(format!("{}:\n want {want}\n  got {got}", outcome["label"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(asset_type("x.JPEG"), Some("image/jpeg"));
}
