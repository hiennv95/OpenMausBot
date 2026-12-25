#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../../src/workspace/history/message_file/image_target.rs"]
mod image_target;

fuzz_target!(|data: (&str, u64)| {
    let (text, offset) = data;
    let Ok(Some(dest)) = image_target::image_target(text, offset) else {
        return;
    };
    assert!(!dest.is_empty() && text.contains(&dest));
    assert!(!dest.contains(['(', ')', '[', ']', '"', '\'', '\n', ' ', '\t', '\r', '`', '<', '\\', '&']));
    assert!(text.contains(&format!("]({dest})")));
});
