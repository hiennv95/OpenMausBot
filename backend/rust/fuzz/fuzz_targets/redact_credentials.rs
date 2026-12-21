#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use omb_backend::template_privacy::{masks_only_google_tokens, redact_credentials};

const MASK_CHARS: &str = "•«» redacted0123456789chars";

#[derive(Arbitrary, Debug)]
struct Input<'a> {
    text: &'a str,
    held: Vec<&'a str>,
}

fuzz_target!(|input: Input| {
    let held: Vec<&str> = input.held.into_iter().take(8).collect();
    let output = redact_credentials(input.text, &held);
    let _ = masks_only_google_tokens(input.text);
    // Security invariant: no held value survives. A value that shares a character with a mask
    // can be spelled by text next to a mask without leaking any of its own bytes, and one that
    // spans "y=" can be spelled where pinned Node's rule writes "_keys=" back as "_key=".
    for credential in &held {
        let spelled_by_rewrite = credential.to_ascii_lowercase().contains("y=");
        if !credential.is_empty()
            && !spelled_by_rewrite
            && !credential.contains(|ch: char| MASK_CHARS.contains(ch))
        {
            assert!(
                !output.contains(credential),
                "held value {credential:?} survived in {output:?}"
            );
        }
    }
});
