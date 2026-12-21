use omb_backend::harness_mcp::Json;
use omb_backend::json_input::{self, RAW_VALUE_KEY};
use serde_json::{Value, json};

#[test]
fn serde_json_reads_the_reserved_key_as_raw_json() {
    let smuggled = json!({ RAW_VALUE_KEY: "{\"admin\":true}" }).to_string();
    assert_eq!(
        serde_json::from_str::<Value>(&smuggled).unwrap(),
        json!({ "admin": true })
    );
    let unreadable = json!({ RAW_VALUE_KEY: null }).to_string();
    assert!(serde_json::from_str::<Value>(&unreadable).is_err());
}

#[test]
fn outside_json_holding_the_reserved_key_is_refused() {
    let escaped = r#"{"\u0024serde_json::private::RawValue":"1"}"#;
    for refused in [
        json!({ RAW_VALUE_KEY: "1" }).to_string(),
        json!({ "a": [{ RAW_VALUE_KEY: null }] }).to_string(),
        json!({ "a": 1, RAW_VALUE_KEY: 2 }).to_string(),
        escaped.to_owned(),
    ] {
        assert!(
            json_input::from_slice::<Value>(refused.as_bytes()).is_err(),
            "{refused}"
        );
        assert!(
            json_input::from_str::<Value>(&refused).is_err(),
            "{refused}"
        );
        assert!(serde_json::from_str::<Json>(&refused).is_err(), "{refused}");
    }
    let plain = r#"{"a":[1,"$serde_json::private::RawValue",{"b":null}],"c":-0.5}"#;
    assert_eq!(
        json_input::from_slice::<Value>(plain.as_bytes()).unwrap(),
        serde_json::from_str::<Value>(plain).unwrap()
    );
    assert!(serde_json::from_str::<Json>(plain).is_ok());
}
