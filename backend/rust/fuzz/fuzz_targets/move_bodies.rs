#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::cloud_send::{arrived, kinds, memory, moves};
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        let _ = moves::scope_asked(&value);
        let _ = moves::lease_asked(&value);
        let _ = arrived::arrived_asked(&value);
        let _ = arrived::home_asked(&value);
        let _ = kinds::put_asked(&value);
        let _ = kinds::verify_asked(&value);
        let _ = memory::merge_asked(&value);
    }
});
