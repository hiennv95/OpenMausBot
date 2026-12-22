#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::bot_link;
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        if bot_link::switch(&value).is_some() || bot_link::pair(&value).is_some() {
            assert!(value.is_object());
        }
    }
    assert!(bot_link::ended(data, 0).len() <= 10);
    let _ = bot_link::record(data, "place");
    if let Ok(text) = std::str::from_utf8(data) {
        let cloud = bot_link::cloud_origin_allowed(text);
        assert!(!cloud || bot_link::link_origin_allowed(text));
    }
});
