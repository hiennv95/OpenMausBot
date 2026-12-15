#![cfg(unix)]

use omb_backend::settings_credentials::{KeyStatus, owner_credential_fields};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

#[test]
fn credential_status_matches_pinned_node() {
    let upstream = std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
        .expect("run through node verification/with-upstream.mjs");
    let output = Command::new("node")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("OMB_VERIFY_UPSTREAM_SOURCE", upstream)
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/fixtures/settings-credentials.mjs"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cases.len(), 9);
    for case in cases {
        let result = owner_credential_fields(&case["config"], |name| {
            case["env"][name].as_str().map(str::to_owned)
        });
        assert_eq!(Value::Object(result), case["expected"], "{}", case["name"]);
    }
}

#[test]
fn omit_hints_for_non_owners_and_unpaired_utf16_suffixes() {
    for (key, owner) in [
        ("long-secret-key-value", false),
        ("fixture-key-that-ends-with-😺abc", true),
        ("elevenchars", true),
    ] {
        assert_eq!(
            serde_json::to_value(KeyStatus::new(Some(key), owner)).unwrap(),
            json!({ "configured": true }),
        );
    }
}
