#![cfg(unix)]

use omb_backend::settings_credentials::{credential_configured, owner_credential_fields};
use omb_backend::settings_status::owner_settings_fields;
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
    assert_eq!(cases.len(), 28);
    for case in cases {
        let env = |name: &str| case["env"][name].as_str().map(str::to_owned);
        let result = owner_credential_fields(&case["config"], env);
        assert_eq!(Value::Object(result), case["expected"], "{}", case["name"]);
        let status = owner_settings_fields(&case["config"].to_string(), env).unwrap();
        assert_eq!(status["live"], case["live"], "{}", case["name"]);
    }
}

#[test]
fn presence_and_owner_hint_boundaries() {
    assert!(!credential_configured(None));
    assert!(!credential_configured(Some("\u{feff}\u{a0}")));
    assert!(credential_configured(Some("long-secret-key-value")));
    for key in ["fixture-key-that-ends-with-😺abc", "elevenchars"] {
        let config = json!({ "openai": { "key": key } });
        let fields = owner_credential_fields(&config, |_| None);
        assert_eq!(fields["openai"], json!({ "configured": true }));
    }
}
