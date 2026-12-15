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
    assert_eq!(cases.len(), 15);
    for case in cases {
        let result = owner_settings_fields(case["config"].as_str().unwrap(), |_| None).unwrap();
        let expected = case["expected"].as_object().unwrap();
        assert_eq!(expected.len(), 20);
        for (field, value) in expected {
            assert_eq!(&result[field], value, "{}: {field}", case["name"]);
        }
    }
    let decision_cases = fixture["decisionCases"].as_array().unwrap();
    assert_eq!(decision_cases.len(), 12);
    for case in decision_cases {
        let result = owner_settings_fields(r#"{"decisions":{"retentionDays":42}}"#, |name| {
            case["env"][name].as_str().map(str::to_owned)
        })
        .unwrap();
        assert_eq!(
            result["decisions"]["retentionDays"], case["expected"],
            "{}",
            case["env"]
        );
    }
    let sign_in_cases = fixture["signInCases"].as_array().unwrap();
    assert_eq!(sign_in_cases.len(), 2);
    for case in sign_in_cases {
        let fields = owner_settings_fields(case["config"].as_str().unwrap(), |name| {
            case["env"][name].as_str().map(str::to_owned)
        })
        .unwrap();
        assert_eq!(fields["signIn"], case["expected"]);
    }
    let header_cases = fixture["headerCases"].as_array().unwrap();
    assert_eq!(header_cases.len(), 14);
    for case in header_cases {
        let fields = owner_settings_fields(case["config"].as_str().unwrap(), |_| None).unwrap();
        assert_eq!(
            fields["openaiCompat"].get("customHeaders"),
            case.get("expected").filter(|expected| !expected.is_null()),
            "{}",
            case["name"]
        );
    }
}
