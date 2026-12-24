#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::workspace_backup::{RestorePaths, check_journal};

fuzz_target!(|data: &[u8]| {
    let Ok(mut value) = omb_backend::json_input::from_slice::<serde_json::Value>(data) else {
        return;
    };
    let _ = check_journal(&value);
    if let Ok(paths) = RestorePaths::new("/home/a/.openmausbot", "/Users/b/.openmausbot") {
        paths.fields(&mut value);
        let _ = paths.message(&mut value);
        if let Some(text) = value.as_str() {
            let _ = paths.text(text);
        }
    }
});
