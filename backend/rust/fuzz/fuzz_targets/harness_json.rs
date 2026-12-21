#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::harness_mcp::Json;
use omb_backend::json_input::{self, RAW_VALUE_KEY};

fn holds_reserved_key(json: &Json) -> bool {
    match json {
        Json::Array(items) => items.iter().any(holds_reserved_key),
        Json::Object(entries) => entries
            .iter()
            .any(|(key, value)| key == RAW_VALUE_KEY || holds_reserved_key(value)),
        _ => false,
    }
}

fuzz_target!(|data: &[u8]| {
    let guarded = json_input::from_slice::<serde_json::Value>(data);
    let Ok(json) = serde_json::from_slice::<Json>(data) else {
        assert!(guarded.is_err(), "the guard admits what Json refuses");
        return;
    };
    assert!(!holds_reserved_key(&json));
    let value = guarded.expect("the guard admits what Json admits");
    let _ = json.js_string();
    let text = serde_json::to_string(&json).unwrap();
    let again: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(again, json);
    assert_eq!(
        json_input::from_str::<serde_json::Value>(&text).unwrap(),
        value
    );
    if let Some(entries) = json.entries() {
        for (key, entry) in entries {
            assert!(json.get(key).is_some());
            let _ = entry.as_str();
        }
    }
});
