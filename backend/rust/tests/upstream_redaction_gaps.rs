//! Where redaction knowingly differs from pinned Node, and where it shares a Node defect.
//! Each test states Node's value, so a change on either side is noticed.

#[path = "support/node_oracle.rs"]
mod node_oracle;

use node_oracle::Oracle;
use omb_backend::template_privacy::redact_credentials;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use serde_json::{Value, json};
use std::cell::RefCell;

fn node(oracle: &mut Oracle, text: &str) -> Value {
    oracle.ask(&json!({"op": "redact", "text": text}))
}

/// Upstream added this shape after the pinned revision.
/// https://github.com/milind-soni/OpenMausBot/commit/40ce3988
#[test]
fn a_google_access_token_is_masked_where_pinned_node_keeps_it() {
    let oracle = RefCell::new(Oracle::start());
    let config = ProptestConfig {
        cases: 500,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    TestRunner::new(config)
        .run(&r"ya29\.[A-Za-z0-9_.+=/-]{20,300}", |token| {
            let text = format!("got {token} ok");
            let pinned = node(&mut oracle.borrow_mut(), &text);
            // A token may hold a shape the pinned list knows, so only its survival is claimed.
            prop_assume!(pinned == json!(text));
            prop_assert_eq!(
                redact_credentials(&text, &[]),
                format!("got «redacted {} chars» ok", token.len())
            );
            Ok(())
        })
        .unwrap();
}

/// Open upstream: an inner pass masks part of a value, and the pass for the whole value no
/// longer matches around the marker. https://github.com/milind-soni/OpenMausBot/issues/9950
#[test]
fn known_gap_fragments_around_a_nested_key_survive_as_in_pinned_node() {
    let mut oracle = Oracle::start();
    for (text, pinned) in [
        (
            "token=pre-sk-proj-abc123def456ghij789.suffix",
            "token=pre-«redacted 27 chars».suffix",
        ),
        (
            "https://user:pre-sk-proj-abc123def456ghij789@example.com",
            "https://user:pre-«redacted 27 chars»@example.com",
        ),
        (
            "Bearer head.sk-abcdefghij0123456789.tail",
            "Bearer head.«redacted 23 chars».tail",
        ),
    ] {
        assert_eq!(node(&mut oracle, text), json!(pinned), "{text}");
        assert_eq!(redact_credentials(text, &[]), pinned, "{text}");
    }
}

/// Shared with pinned Node: a second pass masks more than the first.
#[test]
fn known_gap_basic_authorization_is_not_stable_as_in_pinned_node() {
    let mut oracle = Oracle::start();
    let once = "Authorization: Basic apikey=«redacted 8 chars»";
    let twice = "Authorization: Basic «redacted 7 chars»«redacted 8 chars»";
    for (text, expected) in [
        ("Authorization: Basic apikey=0a_aaA==", once),
        (once, twice),
    ] {
        assert_eq!(node(&mut oracle, text), json!(expected), "{text}");
        assert_eq!(redact_credentials(text, &[]), expected, "{text}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 500,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// A neighbouring shape must not take the lead of a Google token with it.
    #[test]
    fn a_google_access_token_behind_another_key_is_masked(
        behind in prop::sample::select(vec!["glpat-abcdefghijklmnopqrstuvwx", "xai-abcdefghijklmnopqrstuvwx"]),
        join in prop::sample::select(vec![".", "/", " "]),
        secret in "[A-Za-z0-9]{20,40}",
        punctuation in prop::sample::select(vec!["/", "+", "="]),
    ) {
        let output = redact_credentials(&format!("{behind}{join}ya29.{punctuation}{secret}"), &[]);
        prop_assert!(!output.contains(&secret), "{output}");
    }
}
