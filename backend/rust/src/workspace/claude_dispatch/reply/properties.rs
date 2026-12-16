use super::*;
use proptest::prelude::*;

const HELD: &str = "ANTHROPIC_AUTH_TOKEN";

fn secret_body() -> impl Strategy<Value = String> {
    "[A-Za-z0-9]{40,64}"
}

/// Keys recognised by shape, including ones longer than the live matcher's candidate cap.
fn shaped_key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "(sk-|sk-ant-|xai-|gsk_|hf_|ghp_|github_pat_|glpat-|xoxb-|npm_|bak_|AIza)[A-Za-z0-9]{40,64}",
        1 => "(sk-|xai-|hf_|ghp_|glpat-|AIza)[A-Za-z0-9]{150,400}",
        1 => "LLM\\|[0-9]{6,9}\\|[A-Za-z0-9]{16,200}",
        2 => "eyJ[A-Za-z0-9]{8,200}\\.[A-Za-z0-9]{8,200}\\.[A-Za-z0-9]{8,200}",
    ]
}

/// Cuts `text` after the given fractions of its characters.
fn chunks(text: &str, cuts: &[prop::sample::Index]) -> Vec<String> {
    let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    let mut at: Vec<usize> = cuts.iter().map(|cut| ends[cut.index(ends.len())]).collect();
    at.extend([0, text.len()]);
    at.sort_unstable();
    at.dedup();
    at.windows(2)
        .map(|pair| text[pair[0]..pair[1]].to_owned())
        .collect()
}

fn cuts() -> impl Strategy<Value = Vec<prop::sample::Index>> {
    prop_oneof![
        3 => prop::collection::vec(any::<prop::sample::Index>(), 0..12),
        // Every few bytes, so that each key is split many times.
        1 => prop::collection::vec(any::<prop::sample::Index>(), 200..600),
    ]
}

fn publish(env: &[(&str, &str)], deltas: Vec<String>) -> String {
    let env = env
        .iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    let mut stream = Stream::new(&env);
    deltas
        .into_iter()
        .map(|delta| stream.delta(delta))
        .collect()
}

/// The longest run of a secret that may show is shorter than this.
const WINDOW: usize = 12;

fn shows_part_of(output: &str, secret: &str) -> bool {
    secret
        .as_bytes()
        .windows(WINDOW)
        .any(|part| output.contains(std::str::from_utf8(part).expect("ascii secret")))
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 3000,
        max_global_rejects: 200_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_shaped_key_split_across_deltas_is_never_published(
        keys in prop::collection::vec(shaped_key(), 1..4),
        joins in prop::collection::vec(prop::sample::select(vec![" ", ".", "\n", " and đ "]), 3),
        cuts in cuts(),
    ) {
        prop_assume!(!keys.windows(2).any(|pair| pair[0].starts_with("gl") && pair[1].starts_with("eyJ")));
        let mut text = String::from("Key: ");
        for (at, key) in keys.iter().enumerate() {
            text.push_str(key);
            text.push_str(joins[at % joins.len()]);
        }
        text.push_str("done. ");
        let output = publish(&[], chunks(&text, &cuts));
        for key in &keys {
            prop_assert!(!shows_part_of(&output, key), "{output}");
        }
    }

    #[test]
    fn a_key_at_any_distance_behind_a_gitlab_token_is_never_published(
        length in 20usize..220,
        key in shaped_key(),
        cuts in cuts(),
    ) {
        prop_assume!(!key.starts_with("eyJ"));
        let text = format!("glpat-{}.{key} done. ", "g".repeat(length));
        let output = publish(&[], chunks(&text, &cuts));
        prop_assert!(!shows_part_of(&output, &key), "{output}");
    }

    #[test]
    fn a_held_credential_split_across_deltas_is_never_published(
        secret in secret_body(),
        other in secret_body(),
        overlap in 0usize..20,
        before in "[a-zA-Z .đ]{0,20}",
        cuts in cuts(),
    ) {
        // Two held values that share characters, printed as one run.
        let second = format!("{}{other}", &secret[secret.len() - overlap..]);
        let text = format!("{before}{secret}{}{before} end", &second[overlap..]);
        let output = publish(
            &[(HELD, &secret), ("ANTHROPIC_API_KEY", &second)],
            chunks(&text, &cuts),
        );
        prop_assert!(!shows_part_of(&output, &secret), "{output}");
        prop_assert!(!shows_part_of(&output, &second), "{output}");
    }

    #[test]
    fn a_private_goal_envelope_split_across_deltas_is_never_published(
        private in secret_body(),
        nested in any::<bool>(),
        escaped in any::<bool>(),
        closed in any::<bool>(),
        cuts in cuts(),
    ) {
        let close = if escaped { ESCAPED_CLOSE } else { CLOSE };
        let inner = if nested { format!("{OPEN}x{close}{private}") } else { private.clone() };
        let tail = if closed { format!("{close} after ") } else { String::new() };
        let text = format!("before {OPEN}{inner}{tail}");
        let output = publish(&[], chunks(&text, &cuts));
        prop_assert!(!shows_part_of(&output, &private), "{output}");
        prop_assert!(output.starts_with("before "), "{output}");
    }

    #[test]
    fn chunking_never_changes_what_is_published(
        key in shaped_key(),
        held in secret_body(),
        cuts in cuts(),
    ) {
        let text = format!("a {key} b {held} c {OPEN}{held}{CLOSE} d ");
        let env = [(HELD, held.as_str())];
        prop_assert_eq!(
            publish(&env, chunks(&text, &cuts)),
            publish(&env, vec![text.clone()])
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2000,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_saved_reply_shows_no_part_of_overlapping_held_credentials(
        secret in secret_body(),
        other in secret_body(),
        overlap in 0usize..30,
        swap in any::<bool>(),
    ) {
        let second = format!("{}{other}", &secret[secret.len() - overlap..]);
        let text = format!("run: {secret}{} end", &second[overlap..]);
        let mut held = [secret.as_str(), second.as_str()];
        if swap {
            held.reverse();
        }
        let saved = finished(&text, &held);
        prop_assert!(!shows_part_of(&saved, &secret), "{saved}");
        prop_assert!(!shows_part_of(&saved, &second), "{saved}");
    }
}
