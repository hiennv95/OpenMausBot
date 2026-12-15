#![cfg(unix)]

use omb_backend::engine::provider_fleet::provider_fleet;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

#[test]
fn ordered_fleet_and_instance_identity_match_the_pinned_workspace_loader() {
    let output = Command::new("node")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/fixtures/provider-fleet.mjs"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cases.len(), 13);
    for case in cases {
        let fleet = provider_fleet(case["config"].as_str().unwrap().as_bytes()).unwrap();
        let actual: Vec<_> = fleet
            .instances
            .iter()
            .map(|entry| {
                json!({
                    "id": entry.id,
                    "driver": entry.driver,
                    "displayName": entry.display_name,
                    "access": entry.access,
                    "enabled": entry.enabled,
                    "hidden": entry.hidden,
                })
            })
            .collect();
        assert_eq!(json!(actual), case["expected"], "{}", case["name"]);
    }
}

#[test]
fn malformed_explicit_fleet_does_not_select_default_codex() {
    for document in [
        r#"{"instances":[]}"#,
        r#"{"instances":null}"#,
        r#"{"instances":{"codex":{"driver":false}}}"#,
    ] {
        let fleet = provider_fleet(document.as_bytes()).unwrap();
        assert!(fleet.instances.iter().any(|entry| entry.id == "codex"));
        assert!(!fleet.allows_anonymous_codex_catalog());
    }
    assert!(
        provider_fleet(br#"{"instances":{}}"#)
            .unwrap()
            .allows_anonymous_codex_catalog()
    );
}
