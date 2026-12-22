#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::workspace_backup::check_manifest;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = omb_backend::json_input::from_slice::<serde_json::Value>(data) {
        let _ = check_manifest(&value);
    }
});
