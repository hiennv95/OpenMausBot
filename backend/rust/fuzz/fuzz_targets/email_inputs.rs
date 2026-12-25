#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use omb_backend::email::rules::{decode_uri_component, parse_autoconfig, parse_connect, parse_outgoing};
use omb_backend::email::store::Accounts;
use omb_backend::email::wire::{decode_words, parse_response};
use serde_json::Value;

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    body: &'a [u8],
    sealed: &'a [u8],
    imap: &'a [u8],
    text: &'a str,
}

fuzz_target!(|input: Input| {
    if let Ok(body) = omb_backend::json_input::from_slice::<Value>(input.body) {
        if let Some(request) = parse_connect(&body) {
            assert!(!request.password.is_empty());
        }
        let _ = parse_outgoing(&body);
    }
    let (accounts, _) = Accounts::open(Some(input.sealed), Some(&"0".repeat(64)));
    assert!(accounts.0.len() <= 10);
    let _ = parse_response(input.imap);
    let _ = parse_autoconfig(input.text, "x.example");
    let _ = decode_words(input.text);
    let _ = decode_uri_component(input.text);
});
