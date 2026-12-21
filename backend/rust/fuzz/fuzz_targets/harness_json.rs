#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::harness_mcp::Json;

/// serde_json with `raw_value` reads an object whose first key is this token as raw JSON.
const RAW_VALUE_KEY: &[u8] = b"$serde_json::private::RawValue";

fuzz_target!(|data: &[u8]| {
    if data
        .windows(RAW_VALUE_KEY.len())
        .any(|window| window == RAW_VALUE_KEY)
    {
        let _ = serde_json::from_slice::<Json>(data);
        return;
    }
    let Ok(json) = serde_json::from_slice::<Json>(data) else {
        assert!(serde_json::from_slice::<serde_json::Value>(data).is_err());
        return;
    };
    let value: serde_json::Value =
        serde_json::from_slice(data).expect("serde_json reads what Json reads");
    let _ = json.js_string();
    let text = serde_json::to_string(&json).unwrap();
    let again: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(again, json);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        value
    );
    if let Some(entries) = json.entries() {
        for (key, entry) in entries {
            assert!(json.get(key).is_some());
            let _ = entry.as_str();
        }
    }
});
