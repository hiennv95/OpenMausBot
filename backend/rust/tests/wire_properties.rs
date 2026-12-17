#[path = "support/node_oracle.rs"]
mod node_oracle;

use node_oracle::Oracle;
use omb_backend::harness_mcp::Json;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use serde_json::{Value, json};
use std::cell::RefCell;

/// A JSON document written with its keys in the order generated. Keys are distinct and never
/// array indices, which JavaScript reorders.
fn document() -> impl Strategy<Value = String> {
    let quoted = |text: String| Value::String(text).to_string();
    let leaf = prop_oneof![
        Just("null".to_owned()),
        any::<bool>().prop_map(|value| value.to_string()),
        any::<i32>().prop_map(|value| value.to_string()),
        any::<String>().prop_map(quoted),
    ];
    leaf.prop_recursive(4, 40, 6, move |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6)
                .prop_map(|items| format!("[{}]", items.join(","))),
            prop::collection::vec(("[a-zA-Z_ é\"\\\\]{1,6}", inner), 0..6).prop_map(
                move |fields| {
                    let mut seen = std::collections::HashSet::new();
                    let fields: Vec<_> = fields
                        .into_iter()
                        .filter(|(key, _)| seen.insert(key.clone()))
                        .map(|(key, value)| format!("{}:{value}", quoted(key)))
                        .collect();
                    format!("{{{}}}", fields.join(","))
                }
            ),
        ]
    })
}

#[test]
fn forwarded_json_keeps_the_bytes_pinned_node_would_write() {
    let oracle = RefCell::new(Oracle::start());
    let config = ProptestConfig {
        cases: 2000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    TestRunner::new(config)
        .run(&document(), |text| {
            let node = oracle
                .borrow_mut()
                .ask(&json!({"op": "json", "text": text}));
            let parsed: Json = serde_json::from_str(&text).unwrap();
            prop_assert_eq!(
                serde_json::to_string(&parsed).unwrap(),
                node.as_str().unwrap()
            );
            Ok(())
        })
        .unwrap();
}
