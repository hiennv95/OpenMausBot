#![cfg(unix)]

use omb_backend::settings_status::owner_settings_fields;
use serde_json::{Value, json};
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
    assert_eq!(cases.len(), 28);
    for case in cases {
        let result = owner_settings_fields(case["config"].as_str().unwrap(), |_| None).unwrap();
        let expected = case["expected"].as_object().unwrap();
        let config: Value = serde_json::from_str(case["config"].as_str().unwrap()).unwrap();
        assert_eq!(
            expected.len(),
            25 + usize::from(config["threads"]["maxConcurrentPerBot"].is_number())
        );
        #[cfg(target_os = "macos")]
        {
            let desktop = owner_settings_fields(case["config"].as_str().unwrap(), |name| {
                (name == "OMB_DESKTOP_PARENT").then(|| "1".to_owned())
            })
            .unwrap();
            assert_eq!(
                desktop["threads"], case["defaultThreads"],
                "{}: desktop threads",
                case["name"]
            );
            assert_eq!(
                result["threads"], desktop["threads"],
                "{}: standalone threads",
                case["name"]
            );
        }
        for (field, value) in expected {
            if field == "privacy" {
                assert_privacy_status(&result[field], value);
            } else {
                assert_eq!(&result[field], value, "{}: {field}", case["name"]);
            }
        }
    }
    let privacy_cases = fixture["privacyCases"].as_array().unwrap();
    assert_eq!(privacy_cases.len(), 5);
    for case in privacy_cases {
        let result = owner_settings_fields(case["config"].as_str().unwrap(), |name| {
            case["env"][name].as_str().map(str::to_owned)
        })
        .unwrap();
        assert_privacy_status(&result["privacy"], &case["expected"]);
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
    #[cfg(target_os = "macos")]
    assert_standalone_thread_defaults(&fixture);
    #[cfg(target_os = "linux")]
    assert_linux_thread_defaults(&fixture["linuxThreads"]);
}

#[test]
fn workspace_tts_status_omits_inline_endpoint_credentials() {
    for endpoint in [
        "https://account:fixture-secret@speech.example.invalid",
        "https://speech.example.invalid?access_token=fixture-secret",
    ] {
        let config = json!({"tts": {
            "provider": "chatterbox",
            "voice": "fixture-voice",
            "baseUrl": endpoint,
        }});
        let fields = owner_settings_fields(&config.to_string(), |_| None).unwrap();
        assert_eq!(fields["tts"]["baseUrl"], "");
        assert_eq!(fields["tts"]["configured"], false);
        assert_eq!(fields["tts"]["ready"], false);
    }
}

#[cfg(target_os = "macos")]
fn assert_standalone_thread_defaults(fixture: &Value) {
    let threads = |setting: &str| {
        owner_settings_fields("{}", |name| {
            (name == "OMB_TURNS_MAX_RUNNING").then(|| setting.to_owned())
        })
        .unwrap()
        .remove("threads")
    };
    let default = &fixture["results"][0]["defaultThreads"];
    let cases = fixture["threadGateCases"].as_array().unwrap();
    assert_eq!(cases.len(), 8);
    for case in cases {
        let setting = case["setting"].as_str().unwrap();
        assert_eq!(
            threads(setting).as_ref(),
            case["ungated"].as_bool().unwrap().then_some(default),
            "{setting:?}"
        );
    }
}

#[cfg(target_os = "linux")]
fn assert_linux_thread_defaults(linux: &Value) {
    let default = json!({ "maxConcurrentPerBot": linux["defaultThreads"] });
    let cases = linux["gateCases"].as_array().unwrap();
    assert_eq!(cases.len(), 13);
    for case in cases {
        let env = &case["env"];
        let threads = owner_settings_fields("{}", |name| env[name].as_str().map(str::to_owned))
            .unwrap()
            .remove("threads");
        assert_eq!(
            threads.as_ref(),
            case["ungated"].as_bool().unwrap().then_some(&default),
            "{env}"
        );
    }
}

fn assert_privacy_status(actual: &Value, pinned: &Value) {
    let mut expected = pinned.clone();
    expected["usageData"] = Value::Bool(false);
    expected["dailyCheckin"] = Value::Bool(false);
    assert_eq!(actual, &expected);
}
