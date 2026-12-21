use omb_backend::harness_mcp::Json;
use serde_json::Value;

/// JavaScript's shortest round-trip spellings that serde_json's default float parser reads one ulp off.
const NODE_WRITTEN: [&str; 2] = ["6.9999999999999995e-40", "6.666666666666666e52"];

#[test]
fn a_number_node_wrote_is_written_back_unchanged() {
    for text in NODE_WRITTEN {
        let expected = text.parse::<f64>().unwrap();
        let json: Json = serde_json::from_str(text).unwrap();
        assert_eq!(
            serde_json::to_string(&json)
                .unwrap()
                .parse::<f64>()
                .unwrap(),
            expected,
            "{text}"
        );
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(value.as_f64(), Some(expected), "{text}");
        let reread: Value = serde_json::from_str(&value.to_string()).unwrap();
        assert_eq!(reread, value, "{text}");
    }
}
