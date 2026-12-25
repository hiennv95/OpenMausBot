#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::chat_api::{Config, Turn, replay_stream};

fuzz_target!(|data: &[u8]| {
    let Some((&first, bytes)) = data.split_first() else {
        return;
    };
    let _ = replay_stream(bytes, usize::from(first >> 1) + 1, first & 1 == 1);
    if let Ok(text) = std::str::from_utf8(bytes) {
        let _ = Turn::parse(text);
        let _ = Config::parse(text);
    }
});
