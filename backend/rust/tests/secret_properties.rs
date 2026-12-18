#[path = "support/node_oracle.rs"]
mod node_oracle;

use node_oracle::Oracle;
use omb_backend::template_privacy::redact_credentials;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use regex::Regex;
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

/// Deliberate deviation `bearer-whole-token` (verification/deviation-registry.md): a Bearer token
/// that holds another shape gets one mask over its whole length, where Node's value leaves the text
/// around the inner mask. https://github.com/milind-soni/OpenMausBot/issues/9950
fn bearer_whole_token(node: &str) -> String {
    let run = Regex::new(r"((?-u:\b)Bearer\s+)((?:[A-Za-z0-9._~+/=-]|«redacted [0-9]+ chars»)+)")
        .unwrap();
    let marker = Regex::new("«redacted ([0-9]+) chars»").unwrap();
    let mut output = String::new();
    let (mut carried, mut from) = (0, 0);
    while let Some(found) = run.captures_at(node, from) {
        let whole = found.get(0).unwrap();
        let token = &found[2];
        let hidden: usize = marker
            .captures_iter(token)
            .map(|inner| inner[1].parse::<usize>().unwrap())
            .sum();
        let length = hidden + marker.replace_all(token, "").len();
        if marker.is_match(token) && length >= 12 {
            output.push_str(&node[carried..whole.start()]);
            output.push_str(&format!("{}«redacted {length} chars»", &found[1]));
            carried = whole.end();
            from = whole.end();
        } else {
            // A token can end in `Bearer`, so the next lead may start inside this one.
            from = whole.start() + 1;
        }
    }
    output.push_str(&node[carried..]);
    output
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
            prop_assert_eq!(rust, bearer_whole_token(node));
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_bearer_token_holding_a_key_is_one_mask() {
    assert_eq!(
        redact_credentials("Bearer =sk-00aa00AA0A00aaAa", &[]),
        "Bearer «redacted 20 chars»"
    );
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

    /// A Bearer token ends at `|`, `:` and a space, which must not cut what follows in two.
    #[test]
    fn a_secret_that_starts_inside_a_bearer_token_is_masked_whole(
        token in "[a-z]{8,30}[.-]",
        secret in "[A-Za-z0-9]{20,40}",
    ) {
        let inner = format!("hf_{}", "a".repeat(30));
        for text in [
            format!("Bearer {token}LLM|123456|{secret}"),
            format!("Bearer {token}-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----"),
            format!("Bearer {token}{inner}--api-key {secret}"),
            format!("Bearer {token}{inner}.password: {secret}"),
        ] {
            let output = redact_credentials(&text, &[]);
            prop_assert!(!output.contains(&secret), "{output}");
        }
    }

    #[test]
    fn no_key_survives_inside_a_dotted_run_of_keys(keys in prop::collection::vec(provider_key(), 2..5)) {
        let output = redact_credentials(&keys.join("."), &[]);
        for key in &keys {
            prop_assert!(!output.contains(&key[key.len() - 12..]), "{output}");
        }
    }
}
