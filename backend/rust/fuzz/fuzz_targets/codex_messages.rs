#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::codex::{Config, Turn, replay_output};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (events, writes) = replay_output(text, true);
    for event in events.iter().filter(|event| event["type"] == "request.opened") {
        assert!(event["requestId"].is_string());
    }
    // Nothing the app-server prints answers a permission request on its own.
    for write in &writes {
        assert!(write["result"]["decision"] != "accept" && write["result"]["decision"] != "acceptForSession");
        assert!(write["result"]["action"] != "accept");
    }
    let _ = replay_output(text, false);
    let _ = Turn::parse(text);
    let _ = Config::parse(text);
});
