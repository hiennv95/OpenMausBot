use omb_backend::engine::provider_view::member_instances;
use serde_json::{Map, Value};
use std::{path::Path, process::Command};

#[test]
fn client_engine_description_matches_the_pinned_route_without_settings_secrets() {
    let output = Command::new("node")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/fixtures/engine-member-view.mjs"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let case: Value = serde_json::from_slice(&output.stdout).unwrap();
    let described: Vec<Map<String, Value>> =
        serde_json::from_value(case["described"].clone()).unwrap();
    let actual = serde_json::to_value(member_instances(&described)).unwrap();
    assert_eq!(actual.as_array().unwrap().len(), 4);
    assert!(!actual.to_string().contains("settings-private"));
    assert!(!actual.to_string().contains("operator@example.invalid"));
    assert_eq!(actual, case["expected"]);
}
