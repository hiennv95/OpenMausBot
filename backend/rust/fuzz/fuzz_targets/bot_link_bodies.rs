#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::bot_link;
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        if bot_link::switch(&value).is_some() || bot_link::pair(&value).is_some() || bot_link::sync(&value).is_some() {
            assert!(value.is_object());
        }
    }
    assert!(bot_link::ended(data, 0).len() <= 10);
    if let bot_link::Read::Link(state) = bot_link::read(data, "place", 0) {
        let _ = bot_link::status(&state, &|_| false);
        let _ = bot_link::bots(&state, &|_| false);
        let _ = bot_link::unpair(&state, None);
        if let Some(key) = state.get("links").and_then(|links| links.as_object()).and_then(|links| links.keys().next()) {
            let _ = bot_link::end_dial(&state, key);
        }
    }
    if let Some(answer) = bot_link::dial::answer(data) {
        assert!(answer.frames.len() <= 2_000 && answer.frames.iter().all(|(seq, _)| *seq > 0));
    }
    assert!(bot_link::ended_entries(data, 0).len() <= 10);
    if let Ok(text) = std::str::from_utf8(data) {
        let cloud = bot_link::cloud_origin_allowed(text);
        assert!(!cloud || bot_link::link_origin_allowed(text));
        let kept = bot_link::spool::file_name(0, text);
        assert!(!kept.contains('/') && kept.len() <= 124);
    }
});
