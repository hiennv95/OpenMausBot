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

#[test]
fn a_google_access_token_is_masked_like_pinned_node() {
    let oracle = RefCell::new(Oracle::start());
    let config = ProptestConfig {
        cases: 500,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    TestRunner::new(config)
        .run(&r"ya29\.[A-Za-z0-9_.+/-]{20,300}={0,2}", |token| {
            let text = format!("got {token} ok");
            let expected = format!("got «redacted {} chars» ok", token.len());
            prop_assert_eq!(redact_credentials(&text, &[]), expected.clone());
            prop_assert_eq!(node(&mut oracle.borrow_mut(), &text), json!(expected));
            Ok(())
        })
        .unwrap();
}

#[test]
fn dots_that_end_the_sentence_go_with_the_key_where_node_leaves_them() {
    let mut oracle = Oracle::start();
    for (before, dots) in [("Bearer ", "..."), ("token=", "."), ("--token ", "..")] {
        let text = format!("{before}sk-ant-api03-abcdefghij1234567890{dots}");
        assert_eq!(
            redact_credentials(&text, &[]),
            format!("{before}«redacted {} chars»", 33 + dots.len()),
            "{text}"
        );
        assert_eq!(
            node(&mut oracle, &text),
            json!(format!("{before}«redacted 33 chars»{dots}")),
            "{text}"
        );
    }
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

/// Where pinned Node's value differs from Rust's, that is a defect it has. https://github.com/milind-soni/OpenMausBot/issues/9950
struct Gap {
    text: &'static str,
    node: &'static str,
    rust: &'static str,
    masked: &'static str,
}

const GAPS: &[Gap] = &[
    Gap {
        text: "token=pre-sk-proj-abc123def456ghij789.suffix",
        node: "token=«redacted 38 chars»",
        rust: "token=«redacted 38 chars»",
        masked: "sk-proj-abc123def456ghij789",
    },
    Gap {
        text: "https://user:pre-sk-proj-abc123def456ghij789@example.com",
        node: "https://user:«redacted 31 chars»@example.com",
        rust: "https://user:«redacted 31 chars»@example.com",
        masked: "sk-proj-abc123def456ghij789",
    },
    Gap {
        text: "Bearer head.sk-abcdefghij0123456789.tail",
        node: "Bearer «redacted 33 chars»",
        rust: "Bearer «redacted 33 chars»",
        masked: "sk-abcdefghij0123456789",
    },
    // A second pass masks more than the first.
    Gap {
        text: "Authorization: Basic apikey=0a_aaA==",
        node: "Authorization: Basic apikey=«redacted 8 chars»",
        rust: "Authorization: Basic «redacted 15 chars»",
        masked: "0a_aaA==",
    },
    Gap {
        text: "Authorization: Basic apikey=«redacted 8 chars»",
        node: "Authorization: Basic «redacted 7 chars»«redacted 8 chars»",
        rust: "Authorization: Basic «redacted 15 chars»",
        masked: "0a_aaA==",
    },
];

#[test]
fn a_secret_pinned_node_leaves_in_fragments_is_masked_whole() {
    let mut oracle = Oracle::start();
    for gap in GAPS {
        assert_eq!(node(&mut oracle, gap.text), json!(gap.node), "{}", gap.text);
        let output = redact_credentials(gap.text, &[]);
        assert_eq!(output, gap.rust, "{}", gap.text);
        assert!(!output.contains(gap.masked), "{output}");
    }
}

/// Neither pass reads these as one value: a dot is not base64 and a URL password takes no slash.
#[test]
fn a_prefix_in_a_basic_value_or_a_slashed_password_goes_with_its_token() {
    let token = "ya29.a0AfH6SM/synthetic-token_value-1234567890";
    for (before, after) in [
        ("Authorization: Basic ", ""),
        ("https://user:", "@example.com"),
    ] {
        for length in 1..=12 {
            for separator in ['.', '-', '+', '=', '~', '/'] {
                let value = format!("{}{separator}{token}", "p".repeat(length - 1));
                let text = format!("{before}{value}{after}");
                let expected = format!("{before}«redacted {} chars»{after}", value.len());
                assert_eq!(redact_credentials(&text, &[]), expected, "{text}");
            }
        }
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
        head in "[A-Z]{1,10}",
        inner in prop::sample::select(vec![
            "/sk-abcdefghij0123456789", ".xai-abcdefghijklmnopqrstuvwx", ".eyJabcdefgh.abcdefgh.abcdefgh",
        ]),
    ) {
        let token = format!("ya29.{head}{inner}");
        // In prose the text in front of the token belongs to no value.
        let (lead, length) = if context == "got " {
            (prefix.as_str(), token.len())
        } else {
            ("", prefix.len() + token.len())
        };
        prop_assert_eq!(
            redact_credentials(&format!("{context}{prefix}{token}@h"), &[]),
            format!("{context}{lead}«redacted {length} chars»@h")
        );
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
