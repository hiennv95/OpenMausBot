#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::harness_mcp::{Json, coordinate};
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(arguments) = serde_json::from_slice::<Json>(data) {
        if let Ok(body) = coordinate::bridge_body(&arguments) {
            if let Ok(call) = coordinate::route_call(&body) {
                assert!((1..=4).contains(&call.bot_ids.len()));
                assert!(call.files.len() <= 5);
                assert!(!call.message.is_empty());
            }
        }
    }
    if let Ok(body) = json_input::from_slice::<serde_json::Value>(data) {
        if let Ok(call) = coordinate::route_call(&body) {
            let distinct: std::collections::HashSet<_> = call.bot_ids.iter().collect();
            assert_eq!(distinct.len(), call.bot_ids.len());
            assert!(call.message.chars().count() <= coordinate::MESSAGE_MAX);
        }
    }
});
