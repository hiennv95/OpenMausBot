#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::bot_api_door::{base64_head, image_valid, parse_call, preview};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(body) = omb_backend::json_input::from_str::<serde_json::Value>(text) else {
        return;
    };
    if let Ok(call) = parse_call(&body) {
        assert!(!call.message.is_empty());
        let _ = preview(&call.message);
        if let Some(image) = &call.image {
            let (count, head) = base64_head(&image.base64);
            assert!(head.len() <= count.min(12));
            let _ = image_valid(image);
        }
    }
});
