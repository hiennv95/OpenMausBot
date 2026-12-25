#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::mcp_oauth::{Document, sealed};

const KEY: [u8; 32] = [7; 32];
const NAME: &str = "mcp-oauth.sealed";

fuzz_target!(|data: &[u8]| {
    if let Some(document) = Document::parse_text(data) {
        let text = document.text();
        let again = Document::parse_text(text.as_bytes()).expect("a written file reads");
        assert_eq!(again.text(), text);
        let _ = document.holds_secret();
    }
    // A file sealed under another key, or damaged, opens as nothing.
    if let Ok(text) = std::str::from_utf8(data) {
        assert!(sealed::unseal(&KEY, NAME, text).is_none());
    }
});
