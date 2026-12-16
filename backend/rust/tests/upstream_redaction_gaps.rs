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
        .run(&r"ya29\.[A-Za-z0-9_.+/-]{20,300}={0,2}", |token| {
            let text = format!("got {token} ok");
            prop_assert_eq!(
                redact_credentials(&text, &[]),
                format!("got «redacted {} chars» ok", token.len())
            );
            Ok(())
        })
        .unwrap();
    let text = "got ya29.a0AfH6SMsynthetic-token-value-1234567890 ok";
    assert_eq!(node(&mut oracle.borrow_mut(), text), json!(text));
}

/// Inside a value the whole value is one secret, so nothing in front of the token may stay.
#[test]
fn a_google_access_token_inside_a_value_takes_its_prefix_with_it() {
    let mut oracle = Oracle::start();
    let token = "ya29.a0AfH6SMsynthetic-token_value-1234567890";
    for (before, after, separators) in [
        ("token=", "", ".-/+=~"),
        ("api_key: \"", "\"", ".-/+=~"),
        ("X_KEY=", "", ".-/+=~"),
        ("--token ", "", ".-/+=~"),
        ("Bearer ", "", ".-/+=~"),
        // A URL's password cannot hold a slash.
        ("https://user:", "@example.com", ".-+=~"),
    ] {
        for length in 1..=12 {
            for separator in separators.chars() {
                let value = format!("{}{separator}{token}", "p".repeat(length - 1));
                // A dash is not a flag's value, and `--token =x` also reads as `token=x`.
                if value.starts_with('-') || before == "--token " && value.starts_with('=') {
                    continue;
                }
                let text = format!("{before}{value}{after}");
                let expected = format!("{before}«redacted {} chars»{after}", value.len());
                assert_eq!(redact_credentials(&text, &[]), expected, "{text}");
                assert_eq!(node(&mut oracle, &text), json!(expected), "{text}");
            }
        }
    }
}

/// A defect pinned Node has and Rust does not fix yet. Only Node's value is exact, so that
/// masking more in Rust passes. https://github.com/milind-soni/OpenMausBot/issues/9950
struct Gap {
    text: &'static str,
    node: &'static str,
    masked: &'static str,
}

const GAPS: &[Gap] = &[
    Gap {
        text: "token=pre-sk-proj-abc123def456ghij789.suffix",
        node: "token=pre-«redacted 27 chars».suffix",
        masked: "sk-proj-abc123def456ghij789",
    },
    Gap {
        text: "https://user:pre-sk-proj-abc123def456ghij789@example.com",
        node: "https://user:pre-«redacted 27 chars»@example.com",
        masked: "sk-proj-abc123def456ghij789",
    },
    Gap {
        text: "Bearer head.sk-abcdefghij0123456789.tail",
        node: "Bearer head.«redacted 23 chars».tail",
        masked: "sk-abcdefghij0123456789",
    },
    // A second pass masks more than the first.
    Gap {
        text: "Authorization: Basic apikey=0a_aaA==",
        node: "Authorization: Basic apikey=«redacted 8 chars»",
        masked: "0a_aaA==",
    },
    Gap {
        text: "Authorization: Basic apikey=«redacted 8 chars»",
        node: "Authorization: Basic «redacted 7 chars»«redacted 8 chars»",
        masked: "0a_aaA==",
    },
];

#[test]
fn a_gap_shared_with_pinned_node_still_masks_its_secret() {
    let mut oracle = Oracle::start();
    for gap in GAPS {
        assert_eq!(node(&mut oracle, gap.text), json!(gap.node), "{}", gap.text);
        let output = redact_credentials(gap.text, &[]);
        assert!(!output.contains(gap.masked), "{output}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 500,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// A shape inside a Google token must not split it, in a value or on its own.
    #[test]
    fn a_google_access_token_holding_another_key_is_masked_whole(
        context in prop::sample::select(vec!["got ", "token=", "Bearer ", "--token ", "https://u:"]),
        prefix in "([a-z]{0,11}[.])?",
        head in "[A-Z]{8,30}",
        inner in prop::sample::select(vec![
            "/sk-abcdefghij0123456789", ".xai-abcdefghijklmnopqrstuvwx", ".eyJabcdefgh.abcdefgh.abcdefgh",
        ]),
    ) {
        let value = format!("{prefix}ya29.{head}{}{inner}", "q".repeat(20));
        let output = redact_credentials(&format!("{context}{value}@h"), &[]);
        prop_assert!(!output.contains(&head), "{output}");
        prop_assert!(!output.contains("ya29."), "{output}");
        prop_assert!(!output.contains(&inner[1..]), "{output}");
    }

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
