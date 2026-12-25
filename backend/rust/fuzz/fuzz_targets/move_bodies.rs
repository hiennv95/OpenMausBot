#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::cloud_send::{arrived, automations, imported, kinds, memory, moves};
use omb_backend::json_input;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = json_input::from_slice::<serde_json::Value>(data) {
        let _ = moves::scope_asked(&value);
        let _ = moves::lease_asked(&value);
        let _ = arrived::arrived_asked(&value);
        let _ = arrived::home_asked(&value);
        let _ = kinds::put_asked(&value);
        let _ = kinds::verify_asked(&value);
        let _ = imported::parse(&value);
        let _ = automations::arriving_runs(value.get("runs"), "routine", "/from", "/to");
        if let Some(merge) = memory::merge_asked(&value) {
            for (_, text) in &merge.files {
                let _ = memory::memory_lines(text);
                let _ = memory::merge_memory_text(text, text);
            }
        }
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let middle = (0..=text.len() / 2).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
        let (here, incoming) = text.split_at(middle);
        let _ = memory::memory_lines(text);
        let _ = memory::merge_memory_text(here, incoming);
    }
});
