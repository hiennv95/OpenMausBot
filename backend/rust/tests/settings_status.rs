#![cfg(unix)]

use omb_backend::settings_status::owner_settings_fields;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

#[test]
fn workspace_settings_fields_match_the_pinned_owner_endpoint() {
    let upstream = std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
        .expect("run through node verification/with-upstream.mjs");
    let output = Command::new("node")
        .env("OMB_VERIFY_UPSTREAM_SOURCE", upstream)
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../verification/fixtures/settings-status.mjs"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fixture: Value = serde_json::from_slice(&output.stdout).unwrap();
    let cases = fixture["results"].as_array().unwrap();
    assert_eq!(cases.len(), 5);
    for case in cases {
        let result = owner_settings_fields(&case["config"], |_| None);
        let expected = case["expected"].as_object().unwrap();
        assert_eq!(expected.len(), 12);
        for (field, value) in expected {
            assert_eq!(&result[field], value, "{}: {field}", case["name"]);
        }
    }
    let sign_in_cases = fixture["signInCases"].as_array().unwrap();
    assert_eq!(sign_in_cases.len(), 2);
    for case in sign_in_cases {
        let fields = owner_settings_fields(&case["config"], |name| {
            case["env"][name].as_str().map(str::to_owned)
        });
        assert_eq!(fields["signIn"], case["expected"]);
    }
}
