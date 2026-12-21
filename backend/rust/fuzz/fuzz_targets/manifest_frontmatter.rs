#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[derive(Debug)]
enum PreviewError {
    Invalid,
    TooLarge,
}

#[path = "../../src/botmrr/frontmatter.rs"]
mod frontmatter;

/// serde_json with `raw_value` reads an object whose first key is this token as raw JSON.
const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

fn count(value: &serde_json::Value, depth: usize) -> usize {
    assert!(depth <= 33, "manifest nesting exceeds the parser limit");
    1 + match value {
        serde_json::Value::Array(items) => items.iter().map(|item| count(item, depth + 1)).sum(),
        serde_json::Value::Object(fields) => {
            fields.values().map(|item| 1 + count(item, depth + 1)).sum()
        }
        _ => 0,
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(block) = frontmatter::block(text) {
        let _ = block.lines().count();
    }
    for text in [text.to_owned(), format!("---\n{text}\n---\n")] {
        if let Ok(document) = frontmatter::read(&text) {
            let value = serde_json::Value::Object(document);
            assert!(count(&value, 0) <= 32_768 + 1);
            let encoded = serde_json::to_string(&value).unwrap();
            if !encoded.contains(RAW_VALUE_KEY) {
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&encoded).unwrap(),
                    value
                );
            }
        }
    }
});
