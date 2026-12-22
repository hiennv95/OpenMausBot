#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use omb_backend::engine::droid_catalog::{apply_settings, parse_help};

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    help: &'a [u8],
    settings: &'a [u8],
}

fuzz_target!(|input: Input| {
    let Some(listing) = parse_help(&String::from_utf8_lossy(input.help)) else {
        return;
    };
    assert!(!listing.options.is_empty());
    let mut ids = std::collections::HashSet::new();
    for option in &listing.options {
        assert!(ids.insert(option["id"].as_str().expect("an id is text")));
    }
    assert!(ids.contains(listing.default.as_str()));
    if let Some(merged) = apply_settings(listing, input.settings) {
        assert!(!merged.options.is_empty());
    }
});
