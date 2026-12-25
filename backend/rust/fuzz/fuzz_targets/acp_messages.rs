#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::acp::{Config, Engine, Turn, replay_output};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let turn = Turn::parse(r#"{"threadId":"t","text":"x","approvalMode":"ask","cwd":"/work"}"#)
        .expect("fixed turn");
    let engines: Vec<Engine> = Engine::all().collect();
    let engine = engines[data.len() % engines.len()];
    let (_, writes) = replay_output(engine, turn, text, None);
    // Nothing an agent prints selects an option on its own.
    for write in &writes {
        assert!(write["result"]["outcome"]["outcome"] != "selected");
        assert!(write["confirmed"] != true && write["value"].is_null());
    }
    let _ = Turn::parse(text);
    let _ = Config::parse(text);
});
