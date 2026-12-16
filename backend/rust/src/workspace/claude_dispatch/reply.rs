use omb_backend::template_privacy::{PROVIDER_PREFIXES, provider_key_spans, redact_credentials};
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
};

const MASK: &str = "••••••";
const OPEN: &str = "<openmaus-goal>";
const CLOSE: &str = "</openmaus-goal>";
const ESCAPED_CLOSE: &str = "<\\/openmaus-goal>";
const CREDENTIAL_VARIABLES: &[&str] = &[
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

pub(super) struct Stream {
    envelope: EnvelopeStream,
    providers: ProviderStream,
    matchers: Vec<CredentialMatch>,
    pending: String,
    offset: usize,
    masks: VecDeque<Range<usize>>,
    masking: bool,
}

impl Stream {
    pub(super) fn new(env: &BTreeMap<String, String>) -> Self {
        let mut values: Vec<_> = CREDENTIAL_VARIABLES
            .iter()
            .filter_map(|key| env.get(*key))
            .filter(|value| !value.is_empty())
            .cloned()
            .collect();
        values.sort_unstable();
        values.dedup();
        values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        Self {
            envelope: EnvelopeStream::default(),
            providers: ProviderStream::default(),
            matchers: values.into_iter().map(CredentialMatch::new).collect(),
            pending: String::new(),
            offset: 0,
            masks: VecDeque::new(),
            masking: false,
        }
    }

    pub(super) fn delta(&mut self, delta: String) -> String {
        let delta = self.envelope.visible(delta);
        let (delta, shapes) = self.providers.visible(delta);
        if self.matchers.is_empty() && shapes.is_empty() && self.masks.is_empty() {
            if !delta.is_empty() {
                self.masking = false;
            }
            return delta;
        }
        let delta_start = self.offset + self.pending.len();
        let mut masks: Vec<_> = self.masks.drain(..).collect();
        masks.extend(
            shapes
                .into_iter()
                .map(|span| delta_start + span.start..delta_start + span.end),
        );
        for (index, byte) in delta.bytes().enumerate() {
            let end = delta_start + index + 1;
            for value in &mut self.matchers {
                if value.advance(byte) {
                    masks.push((end - value.text.len()).max(self.offset)..end);
                }
            }
        }
        masks.sort_unstable_by_key(|mask| mask.start);
        for mask in masks {
            if let Some(last) = self.masks.back_mut().filter(|last| last.end >= mask.start) {
                last.end = last.end.max(mask.end);
            } else {
                self.masks.push_back(mask);
            }
        }

        self.pending.push_str(&delta);
        let held = self
            .matchers
            .iter()
            .map(|value| value.prefix)
            .max()
            .unwrap_or(0);
        self.release(self.offset + self.pending.len() - held)
    }

    pub(super) fn finish_item(&mut self) {
        self.envelope = EnvelopeStream::default();
        self.providers = ProviderStream::default();
        for value in &mut self.matchers {
            value.prefix = 0;
        }
        self.pending.clear();
        self.offset = 0;
        self.masks.clear();
        self.masking = false;
    }

    pub(super) fn held_credentials(&self) -> Vec<&str> {
        self.matchers
            .iter()
            .map(|value| value.text.as_str())
            .collect()
    }

    fn release(&mut self, end: usize) -> String {
        let mut output = String::new();
        let mut at = self.offset;
        while let Some(mask) = self.masks.front_mut().filter(|mask| mask.start < end) {
            if at < mask.start {
                output.push_str(&self.pending[at - self.offset..mask.start - self.offset]);
                self.masking = false;
            }
            if !self.masking {
                output.push_str(MASK);
                self.masking = true;
            }
            at = end.min(mask.end);
            if at == mask.end {
                self.masks.pop_front();
            } else {
                mask.start = at;
            }
        }
        if at < end {
            output.push_str(&self.pending[at - self.offset..end - self.offset]);
            self.masking = false;
        }
        self.pending.drain(..end - self.offset);
        self.offset = end;
        output
    }
}

const MAX_PROVIDER_CANDIDATE: usize = 160;

#[derive(Default)]
struct ProviderStream {
    pending: String,
    previous_word: bool,
    /// Set while an over-long candidate continues into the next delta.
    oversized: Option<Run>,
}

impl ProviderStream {
    fn visible(&mut self, delta: String) -> (String, Vec<Range<usize>>) {
        let mut input = if self.pending.is_empty() {
            delta
        } else {
            let mut input = std::mem::take(&mut self.pending);
            input.push_str(&delta);
            input
        };
        let mut spans = Vec::new();
        let mut at = 0;
        if let Some(mut run) = self.oversized {
            at = input.bytes().take_while(|byte| run.take(*byte)).count();
            if at != 0 {
                spans.push(0..at);
            }
            self.oversized = (at == input.len()).then_some(run);
        }
        let mut run_end = 0;
        let mut run = Run::default();
        while at < input.len() {
            let rest = &input[at..];
            let previous_word = if at == 0 {
                self.previous_word
            } else {
                ascii_word(input.as_bytes()[at - 1])
            };
            if !previous_word && rest.as_bytes()[0].is_ascii_alphanumeric() {
                if PROVIDER_PREFIXES.iter().any(|lead| rest.starts_with(lead)) {
                    if at >= run_end {
                        run = Run::default();
                        run_end = at + rest.bytes().take_while(|byte| run.take(*byte)).count();
                    }
                    let length = run_end - at;
                    if length <= MAX_PROVIDER_CANDIDATE {
                        if run_end == input.len() {
                            break;
                        }
                        spans.extend(
                            provider_key_spans(&input[at..run_end])
                                .map(|span| at + span.start..at + span.end),
                        );
                        at = run_end;
                        continue;
                    }

                    let cap = &rest[..MAX_PROVIDER_CANDIDATE + 1];
                    let confirmed: Vec<_> = provider_key_spans(cap).collect();
                    if could_complete_after_cap(cap)
                        || confirmed.iter().any(|span| {
                            span.end == cap.len()
                                || (span.start == 0
                                    && span.end + 1 == cap.len()
                                    && cap.ends_with('.')
                                    && ["glpat-", "gldt-", "glrt-", "glrtr-"]
                                        .iter()
                                        .any(|lead| cap.starts_with(lead)))
                        })
                    {
                        spans.push(at..run_end);
                        self.oversized = (run_end == input.len()).then_some(run);
                        at = run_end;
                        continue;
                    }
                    // Scan on from the next byte: a confirmed match can end inside the
                    // prefix of a following key.
                    spans.extend(
                        confirmed
                            .into_iter()
                            .map(|span| at + span.start..at + span.end),
                    );
                } else if PROVIDER_PREFIXES.iter().any(|lead| lead.starts_with(rest)) {
                    break;
                }
            }
            at += rest
                .chars()
                .next()
                .expect("nonempty reply suffix")
                .len_utf8();
        }
        if at != 0 {
            self.previous_word = ascii_word(input.as_bytes()[at - 1]);
        }
        self.pending = input.split_off(at);
        (input, spans)
    }
}

fn could_complete_after_cap(candidate: &str) -> bool {
    if let Some(first) = candidate.strip_prefix("LLM|") {
        return first.split_once('|').map_or_else(
            || first.bytes().all(|byte| byte.is_ascii_digit()),
            |(account, key)| {
                account.len() >= 6
                    && account.bytes().all(|byte| byte.is_ascii_digit())
                    && key.bytes().all(|byte| ascii_word(byte) || byte == b'-')
            },
        );
    }
    let Some(rest) = candidate.strip_prefix("eyJ") else {
        return false;
    };
    let mut parts = rest.split('.').peekable();
    let mut count = 0;
    while let Some(part) = parts.next() {
        count += 1;
        if count > 3
            || !part.bytes().all(|byte| ascii_word(byte) || byte == b'-')
            || (parts.peek().is_some() && part.len() < 8)
        {
            return false;
        }
    }
    true
}

fn ascii_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn provider_candidate_byte(byte: u8) -> bool {
    ascii_word(byte) || matches!(byte, b'-' | b'.' | b'|')
}

/// The bytes one candidate may hold. A Google access token also carries base64 punctuation.
#[derive(Clone, Copy, Default)]
struct Run {
    tail: [u8; 5],
    google: bool,
}

impl Run {
    fn take(&mut self, byte: u8) -> bool {
        let taken =
            provider_candidate_byte(byte) || self.google && matches!(byte, b'+' | b'=' | b'/');
        if taken {
            self.tail.rotate_left(1);
            self.tail[4] = byte;
            self.google |= &self.tail == b"ya29.";
        }
        taken
    }
}

#[derive(Default)]
struct EnvelopeStream {
    depth: usize,
    suffix: String,
}

impl EnvelopeStream {
    fn visible(&mut self, delta: String) -> String {
        if self.depth == 0 && self.suffix.is_empty() && !delta.contains('<') {
            return delta;
        }

        let mut input = std::mem::take(&mut self.suffix);
        input.push_str(&delta);
        let mut rest = input.as_str();
        let mut visible = String::new();
        while let Some(at) = rest.find('<') {
            if self.depth == 0 {
                visible.push_str(&rest[..at]);
            }
            rest = &rest[at..];
            if let Some(after) = rest.strip_prefix(OPEN) {
                self.depth += 1;
                rest = after;
            } else if let Some(after) = rest
                .strip_prefix(CLOSE)
                .or_else(|| rest.strip_prefix(ESCAPED_CLOSE))
            {
                self.depth = self.depth.saturating_sub(1);
                rest = after;
            } else if [OPEN, CLOSE, ESCAPED_CLOSE]
                .iter()
                .any(|tag| tag.starts_with(rest))
            {
                self.suffix.push_str(rest);
                return visible;
            } else {
                if self.depth == 0 {
                    visible.push('<');
                }
                rest = &rest[1..];
            }
        }
        if self.depth == 0 {
            visible.push_str(rest);
        }
        visible
    }
}

struct CredentialMatch {
    text: String,
    fallback: Vec<usize>,
    prefix: usize,
}

impl CredentialMatch {
    fn new(text: String) -> Self {
        let mut fallback = vec![0; text.len()];
        let mut matched = 0;
        let bytes = text.as_bytes();
        for (index, &byte) in bytes.iter().enumerate().skip(1) {
            matched = advance(bytes, &fallback, matched, byte);
            fallback[index] = matched;
        }
        Self {
            text,
            fallback,
            prefix: 0,
        }
    }

    fn advance(&mut self, byte: u8) -> bool {
        self.prefix = advance(self.text.as_bytes(), &self.fallback, self.prefix, byte);
        if self.prefix == self.text.len() {
            self.prefix = self.fallback[self.prefix - 1];
            true
        } else {
            false
        }
    }
}

fn advance(needle: &[u8], fallback: &[usize], mut prefix: usize, byte: u8) -> usize {
    while prefix > 0 && needle[prefix] != byte {
        prefix = fallback[prefix - 1];
    }
    prefix + usize::from(needle[prefix] == byte)
}

pub(super) fn finished(text: &str, held_credentials: &[&str]) -> String {
    if !text.contains("openmaus-goal>") {
        return redact_credentials(text, held_credentials);
    }
    let mut visible = text.to_owned();
    while let Some((at, length)) = [CLOSE, ESCAPED_CLOSE]
        .into_iter()
        .filter_map(|close| visible.find(close).map(|at| (at, close.len())))
        .min_by_key(|(at, _)| *at)
    {
        let start = visible[..at].rfind(OPEN).unwrap_or(at);
        visible.replace_range(start..at + length, "");
    }
    if let Some(at) = visible.find(OPEN) {
        visible.truncate(at);
    }
    redact_credentials(
        visible.trim_matches(|ch: char| (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}'),
        held_credentials,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(values: &[(&str, &str)]) -> Stream {
        let env = values
            .iter()
            .map(|&(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Stream::new(&env)
    }

    #[test]
    fn fragments_and_overlaps_do_not_reach_live_replies() {
        let mut stream = stream(&[
            ("ANTHROPIC_AUTH_TOKEN", "abcd"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "cdef"),
        ]);
        assert_eq!(stream.delta("say ab".into()), "say ");
        assert_eq!(stream.delta("cd".into()), MASK);
        assert_eq!(stream.delta("ef now".into()), " now");
        assert!(stream.pending.is_empty());
    }

    #[test]
    fn ambiguous_suffix_is_released_on_mismatch_and_discarded_at_item_boundary() {
        let mut stream = stream(&[
            ("ANTHROPIC_AUTH_TOKEN", "đúng"),
            ("OMB_OPENAI_API_KEY", "plain"),
        ]);
        assert_eq!(stream.delta("plain đ".into()), "plain ");
        assert_eq!(stream.delta("i".into()), "đi");
        assert_eq!(stream.delta("đú".into()), "");
        stream.finish_item();
        assert_eq!(stream.delta("ng plain".into()), "ng plain");
    }

    #[test]
    fn repeated_prefix_retains_a_bounded_suffix() {
        let mut stream = stream(&[("ANTHROPIC_AUTH_TOKEN", "aaaaaab")]);
        let output: String = (0..256).map(|_| stream.delta("a".into())).collect();
        assert_eq!(output, "a".repeat(250));
        assert_eq!(stream.pending, "aaaaaa");
        assert_eq!(stream.delta("b!".into()), format!("{MASK}!"));
    }

    #[test]
    fn live_replies_skip_split_envelopes_and_keep_surrounding_text() {
        let mut stream = stream(&[("ANTHROPIC_AUTH_TOKEN", "heldtoken")]);
        assert_eq!(stream.delta("Visible held<open".into()), "Visible ");
        assert_eq!(
            stream.delta("maus-goal>outer<openmaus-goal>inner</openmaus-goal>".into()),
            ""
        );
        assert_eq!(stream.delta(r"outer<\/open".into()), "");
        assert_eq!(
            stream.delta("maus-goal>token end".into()),
            format!("{MASK} end")
        );
        assert_eq!(stream.delta(" <openmaus-goal>dangling".into()), " ");
        stream.finish_item();
        assert_eq!(stream.delta("Next item".into()), "Next item");
    }

    #[test]
    fn provider_keys_and_jwts_are_redacted_across_every_split() {
        for key in [
            "AKIA0123456789ABCDEF".to_owned(),
            format!("SG.{}.{}", "a".repeat(22), "b".repeat(43)),
            format!("glpat-{}.codex", "x".repeat(20)),
            "eyJabcdefgh.ijklmnop.qrstuvwx".to_owned(),
            format!("sk-ant-api03-{}", "x".repeat(38)),
        ] {
            let input = format!("Chào {key}, next.");
            for split in input.char_indices().map(|(at, _)| at) {
                let mut stream = stream(&[]);
                let mut output = stream.delta(input[..split].to_owned());
                output.push_str(&stream.delta(input[split..].to_owned()));
                assert_eq!(output, format!("Chào {MASK}, next."), "split {split}");
            }
        }
    }

    #[test]
    fn ordinary_words_and_near_misses_remain_visible() {
        let input = format!(
            "Chào AKIA0123456789ABCDEFX, sk-ant-api03-short and omd_{}x. ",
            "a".repeat(43)
        );
        let mut stream = stream(&[]);
        let output: String = input
            .chars()
            .map(|ch| stream.delta(ch.to_string()))
            .collect();
        assert_eq!(output, input);
        assert_eq!(stream.delta("left sk-".into()), "left ");
        stream.finish_item();
        assert_eq!(stream.delta("normal".into()), "normal");
        assert_eq!(finished("left sk-", &[]), "left sk-");
    }

    #[test]
    fn a_long_provider_candidate_stays_masked_until_its_delimiter() {
        let mut stream = stream(&[]);
        assert_eq!(stream.delta("text sk-".into()), "text ");
        let output: String = (0..40).map(|_| stream.delta("x".repeat(10))).collect();
        assert_eq!(output, MASK);
        assert_eq!(stream.delta("xxxx, next".into()), ", next");
    }

    #[test]
    fn overlapping_held_and_provider_credentials_are_masked_together() {
        let mut overlapping = stream(&[("ANTHROPIC_AUTH_TOKEN", "ant-api03")]);
        assert_eq!(overlapping.delta("sk-ant-".into()), "");
        assert_eq!(
            overlapping.delta("api03-abcdefghijklmnopqrstuvwxyz tail".into()),
            format!("{MASK} tail")
        );

        let held = "before sk-abcdefghijklmnopqrstuvwxyz after";
        let mut containing = stream(&[("ANTHROPIC_AUTH_TOKEN", held)]);
        assert_eq!(containing.delta("before sk-abcdefghijkl".into()), "");
        assert_eq!(
            containing.delta("mnopqrstuvwxyz after rest".into()),
            format!("{MASK} rest")
        );
    }

    #[test]
    fn overlong_impossible_exact_tokens_stay_visible() {
        for malformed in [
            format!("ntn_{}", "x".repeat(200)),
            format!("ASIA{}", "x".repeat(200)),
            format!("LLM|{}", "x".repeat(200)),
        ] {
            let mut stream = stream(&[]);
            let input = format!("{malformed} ");
            let output: String = input
                .chars()
                .map(|ch| stream.delta(ch.to_string()))
                .collect();
            assert_eq!(output, input);
        }
    }

    #[test]
    fn independent_live_keys_receive_independent_masks() {
        let mut stream = stream(&[]);
        let key = "AKIA0123456789ABCDEF";
        assert_eq!(stream.delta(format!("{key} ")), format!("{MASK} "));
        assert_eq!(stream.delta("visible".into()), "visible");
        assert_eq!(stream.delta(format!(" {key}.")), " ");
        assert_eq!(stream.delta(" end".into()), format!("{MASK}. end"));
    }

    #[test]
    fn a_valid_fixed_key_does_not_hide_adjacent_long_prose() {
        let input = format!("AKIA0123456789ABCDEF.{} ", "a".repeat(200));
        let want = format!("{MASK}.{} ", "a".repeat(200));
        let mut whole = stream(&[]);
        assert_eq!(whole.delta(input.clone()), want);
        let mut split = stream(&[]);
        let output: String = input
            .chars()
            .map(|ch| split.delta(ch.to_string()))
            .collect();
        assert_eq!(output, want);
    }

    #[test]
    fn oversized_gitlab_key_with_a_dot_at_the_cap_stays_masked() {
        let lead = format!("glpat-{}.", "a".repeat(MAX_PROVIDER_CANDIDATE - 6));
        let mut split = stream(&[]);
        assert_eq!(split.delta(lead.clone()), MASK);
        assert_eq!(split.delta("rest tail".into()), " tail");
        let mut whole = stream(&[]);
        assert_eq!(
            whole.delta(format!("{lead}rest tail")),
            format!("{MASK} tail")
        );
    }

    #[test]
    fn finished_replies_hide_private_envelopes_and_credentials() {
        let input = r#" Visible <openmaus-goal>{"private":true}<\/openmaus-goal> known-token sk-ant-api03-abcdefghijklmnopqrstuvwxyz <openmaus-goal>dangling"#;
        let want = format!("Visible  {MASK} «redacted 39 chars»");
        assert_eq!(finished(input, &["known-token"]), want);
        assert_eq!(finished(" plain text ", &[]), " plain text ");
    }
}

#[cfg(test)]
mod properties;
