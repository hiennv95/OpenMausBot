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

/// What comes before a value that is masked for its place rather than its shape.
const LEADS: [&str; 5] = [
    r"(?-u:\b)Bearer\s+",
    r#"(?i:Authorization["']?\s*[:=]\s*["']?Basic\s+)"#,
    r#"(?i:(?:api[_-]?key|apikey|secret|token|password|passwd|authorization|auth[_-]?token|access[_-]?key|private[_-]?key)s?["']?\s*[=:]\s*["']?)"#,
    r#"(?i:[_-]keys?=["']?)"#,
    r#"(?i:--(?:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+)["']?)"#,
];

/// Deliberate deviation `value-whole-mask` (verification/deviation-registry.md): a value that holds
/// another shape gets one mask over its whole length, where Node's value leaves the text around the
/// inner mask. https://github.com/milind-soni/OpenMausBot/issues/9950
fn values_whole(node: &str, text: &str) -> String {
    let values = Regex::new(&format!(
        "({})((?:[A-Za-z0-9._~+/=-]|«redacted [0-9]+ chars»)+)",
        LEADS.join("|")
    ))
    .unwrap();
    let url = Regex::new(
        r#"(?i)([a-z][a-z0-9+.-]{0,31}://[^\s/:@'"]+:)((?:[^\s@'"«»]|«redacted [0-9]+ chars»)+)@"#,
    )
    .unwrap();
    let whole = one_mask_per_value(&one_mask_per_value(node, &values, "", ""), &url, "@", "//");
    // A lead can itself be masked, as `Bearer` is after `--token`. Only the text still shows it.
    let led = LEADS.map(|lead| {
        // The name of a key opens a value only where a word starts.
        let start = if lead == LEADS[2] {
            "(?:^|[^A-Za-z0-9])"
        } else {
            ""
        };
        Regex::new(&format!("{start}{lead}([A-Za-z0-9._~+/=-]+)")).unwrap()
    });
    let values: Vec<&str> = led
        .iter()
        .flat_map(|led| led.captures_iter(text))
        .map(|found| found.get(1).unwrap().as_str())
        .collect();
    Regex::new(r#"(»["'\s=:]+)«redacted ([0-9]+) chars»([._~+/=-]+)"#)
        .unwrap()
        .replace_all(&whole, |found: &regex::Captures| {
            let length = found[2].parse::<usize>().unwrap() + found[3].len();
            if values
                .iter()
                .any(|value| value.len() == length && value.ends_with(&found[3]))
            {
                format!("{}«redacted {length} chars»", &found[1])
            } else {
                found[0].to_owned()
            }
        })
        .into_owned()
}

fn one_mask_per_value(text: &str, values: &Regex, after: &str, not_after_lead: &str) -> String {
    let marker = Regex::new("«redacted ([0-9]+) chars»").unwrap();
    let mut output = String::new();
    let (mut carried, mut from) = (0, 0);
    while let Some(found) = values.captures_at(text, from) {
        let whole = found.get(0).unwrap();
        let value = &found[2];
        let hidden: usize = marker
            .captures_iter(value)
            .map(|inner| inner[1].parse::<usize>().unwrap())
            .sum();
        let length = hidden + marker.replace_all(value, "").encode_utf16().count();
        let prose = found[1].starts_with("Bearer") && length < 12;
        let authority = !not_after_lead.is_empty() && value.starts_with(not_after_lead);
        if marker.is_match(value) && !prose && !authority {
            output.push_str(&text[carried..whole.start()]);
            output.push_str(&format!("{}«redacted {length} chars»{after}", &found[1]));
            carried = whole.end();
            from = whole.end();
        } else {
            // A value can end in a lead, so the next one may start inside this match.
            from = whole.start() + text[whole.start()..].chars().next().unwrap().len_utf8();
        }
    }
    output.push_str(&text[carried..]);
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
            prop_assert_eq!(rust, values_whole(node, &text));
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_bearer_token_after_a_flag_is_one_mask() {
    let text = "--token Bearer sk-aaA0AAa00A00AA0A.";
    let whole = "--token «redacted 6 chars» «redacted 20 chars»";
    assert_eq!(redact_credentials(text, &[]), whole);
    let node = "--token «redacted 6 chars» «redacted 19 chars».";
    assert_eq!(values_whole(node, text), whole);
    assert_eq!(values_whole(node, "sk-aaA0AAa00A00AA0A."), node);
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
