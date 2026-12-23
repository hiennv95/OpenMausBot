#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::cloud_send::bodies::{VERIFY_IDS, names, verify};
use omb_backend::cloud_send::transcript::{attached_paths, row_names, stored_name};
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        if let Some(asked) = verify(&value) {
            assert!(asked.len() <= 200);
            let held: usize = asked.iter().map(|one| one.ids.len() + one.path.as_ref().map_or(0, |path| path.ids.len())).sum();
            assert!(held <= 2 * VERIFY_IDS);
        }
        if let Some(listed) = names(&value) {
            assert!(listed.len() <= 2000);
        }
        for name in row_names(&value, "/data") {
            assert!(stored_name(&name));
        }
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = attached_paths(text);
    }
});
