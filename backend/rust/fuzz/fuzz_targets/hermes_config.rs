#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::engine::hermes_catalog::{config_default, uses_probed_provider, words, yaml};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok(config) = yaml(&text) {
        if let Some((model, _)) = config_default(&config) {
            assert!(!model.is_empty());
        }
        let _ = uses_probed_provider(&config);
    }
    let _ = words(&text);
});
