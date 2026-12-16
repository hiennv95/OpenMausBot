#[path = "support/node_oracle.rs"]
mod node_oracle;

use node_oracle::Oracle;
use omb_backend::template_privacy::redact_credentials;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use serde_json::json;
use std::cell::RefCell;

/// A provider-shaped key: unmistakably a credential wherever a word starts.
fn provider_key() -> impl Strategy<Value = String> {
    prop_oneof![
        "sk-(ant-|proj-|live-|test-)?[A-Za-z0-9]{16,40}",
        "(sk|rk)_(live|test)_[A-Za-z0-9]{16,40}",
        "xai-[A-Za-z0-9]{20,40}",
        "gsk_[A-Za-z0-9]{40,60}",
        "csk-[A-Za-z0-9]{32,48}",
        "LLM\\|[0-9]{6,9}\\|[A-Za-z0-9]{16,30}",
        "hf_[A-Za-z0-9]{30,40}",
        "(ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,36}",
        "github_pat_[A-Za-z0-9]{20,40}",
        "gl(pat|dt|rt|rtr)-[A-Za-z0-9]{20,30}",
        "xox[abposr]-[A-Za-z0-9]{20,30}",
        "(AKIA|ASIA)[0-9A-Z]{16}",
        "AIza[0-9A-Za-z]{30,40}",
        "npm_[A-Za-z0-9]{20,36}",
        "ntn_[A-Za-z0-9]{46}",
        "pplx-[A-Za-z0-9]{48}",
        "bak_[A-Za-z0-9]{20,30}",
        "om[dg]_[A-Za-z0-9]{43}",
        "eyJ[A-Za-z0-9]{8,30}\\.[A-Za-z0-9]{8,30}\\.[A-Za-z0-9]{8,30}",
    ]
}

/// Text that sits next to secrets in real transcripts, including half-formed shapes.
fn fragment() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => provider_key(),
        3 => prop::sample::select(vec![
            "Bearer ", "Authorization: Basic ", "authorization", "api_key", "API-KEY", "apikey",
            "secret", "token", "password", "passwd", "auth_token", "access-key", "private_key",
            "_key", "-keys", "=", ": ", "\"", "'", " ", "\n", "--token ", "--password=", "--api-key ",
            "://", "https://", "postgres://", "@", ":", "/", ".", "-", "_", "|", "«redacted 4 chars»",
            "-----BEGIN RSA PRIVATE KEY-----", "-----END RSA PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----", "eyJ", "sk-", "ghp_", "xoxb-", "AKIA", "đ", "é", "😀",
            "\u{a0}", "\u{2028}",
        ]).prop_map(str::to_owned),
        2 => "[A-Za-z0-9._~+/=-]{1,20}",
    ]
}

fn transcript() -> impl Strategy<Value = String> {
    prop::collection::vec(fragment(), 0..12).prop_map(|parts| parts.concat())
}

fn config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn visible(text: &str) -> String {
    let mut parts = text.split("«redacted ");
    let mut output = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        output.push_str(part.split_once(" chars»").map_or(part, |(_, rest)| rest));
    }
    output
}

/// Node's value shows the open defect: part of a value still stands beside its mask.
/// https://github.com/milind-soni/OpenMausBot/issues/9950
fn left_a_fragment(node: &str) -> bool {
    let value = |ch: char| ch.is_ascii_alphanumeric() || "._~+/-".contains(ch);
    node.match_indices("«redacted ")
        .any(|(at, _)| node[..at].chars().next_back().is_some_and(value))
        || node
            .match_indices(" chars»")
            .any(|(at, end)| node[at + end.len()..].chars().next().is_some_and(value))
}

/// Everything `rust` shows, `node` shows too, and `node` shows more.
fn shows_less(rust: &str, node: &str) -> bool {
    let (rust, node) = (visible(rust), visible(node));
    let mut rest = node.chars();
    rust.len() < node.len() && rust.chars().all(|ch| rest.any(|other| other == ch))
}

#[test]
fn redaction_matches_pinned_node_on_arbitrary_transcripts() {
    let oracle = RefCell::new(Oracle::start());
    TestRunner::new(config(3000))
        .run(&transcript(), |text| {
            let node = oracle
                .borrow_mut()
                .ask(&json!({"op": "redact", "text": text}));
            let node = node.as_str().unwrap();
            let rust = redact_credentials(&text, &[]);
            if !(left_a_fragment(node) && shows_less(&rust, node)) {
                prop_assert_eq!(rust, node);
            }
            Ok(())
        })
        .unwrap();
}

proptest! {
    #![proptest_config(config(2000))]

    #[test]
    fn a_provider_key_never_survives_redaction(
        before in transcript(),
        key in provider_key(),
        after in transcript(),
    ) {
        // A newline on each side keeps the key at a word boundary whatever surrounds it.
        let output = redact_credentials(&format!("{before}\n{key}\n{after}"), &[]);
        prop_assert!(!output.contains(&key), "{output}");
    }

    #[test]
    fn no_key_survives_inside_a_dotted_run_of_keys(keys in prop::collection::vec(provider_key(), 2..5)) {
        let output = redact_credentials(&keys.join("."), &[]);
        for key in &keys {
            prop_assert!(!output.contains(&key[key.len() - 12..]), "{output}");
        }
    }
}
