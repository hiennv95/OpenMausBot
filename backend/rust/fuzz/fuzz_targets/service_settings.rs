#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::postiz::{self, AuthState};
use omb_backend::x_connector::parse_included_usage;

const KEY: &str = "fuzz-key-never-shown";

fuzz_target!(|data: &[u8]| {
    let Ok(value) = omb_backend::json_input::from_slice::<serde_json::Value>(data) else {
        return;
    };
    let cloud = postiz::cloud(None);
    let _ = postiz::entry(&value, &cloud);
    let _ = postiz::key_check_input(&value);
    let status = postiz::status(&value, KEY, &cloud, |_| AuthState::SignedIn);
    assert!(!status.to_string().contains(KEY) || value.to_string().contains(KEY));
    let _ = parse_included_usage(&value);
});
