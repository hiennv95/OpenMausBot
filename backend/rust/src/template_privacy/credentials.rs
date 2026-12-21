use super::{Captures, LazyLock, Regex, ascii_word, replace};

fn mask(value: &str) -> String {
    format!("«redacted {} chars»", value.encode_utf16().count())
}

fn pem(input: String) -> String {
    let begin = pem_begin();
    let end = pattern!(r"-----END [A-Z ]*PRIVATE KEY-----");
    let mut output = String::new();
    let mut from = 0;
    while let Some(opening) = begin.find_at(&input, from) {
        let Some(closing) = end.find_at(&input, opening.end()) else {
            break;
        };
        output.push_str(&input[from..opening.end()]);
        output.push('\n');
        let body = input[opening.end()..closing.start()].trim();
        if pattern!(r"^«redacted [0-9]+ chars»$").is_match(body) {
            output.push_str(body);
        } else {
            output.push_str(&mask(body));
        }
        output.push('\n');
        output.push_str(closing.as_str());
        from = closing.end();
    }
    if from == 0 {
        return input;
    }
    output.push_str(&input[from..]);
    output
}

fn pem_begin() -> &'static Regex {
    pattern!(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")
}

/// Security invariant: a value holding a masked shape is one secret, so it gets one mask. It runs
/// after every other pass: masking a value earlier hides a flag name or a key's lead inside it, and
/// what that named stays in the text.
fn mask_values_whole(input: String) -> String {
    let marker = pattern!(r"«redacted ([0-9]+) chars»");
    let whole = |value: &str| {
        let hidden = marker.captures_iter(value).fold(0usize, |sum, inner| {
            sum.saturating_add(inner[1].parse().unwrap_or(0))
        });
        let shown = marker.replace_all(value, "").encode_utf16().count();
        marker.is_match(value).then(|| hidden.saturating_add(shown))
    };
    let output = replace(
        input,
        pattern!(
            r#"(?x)(
    (?-u:\b)Bearer\s+
    |(?i:Authorization["']?\s*[:=]\s*["']?Basic\s+)
    |(?i:(?:api[_-]?key|apikey|secret|token|password|passwd|authorization|auth[_-]?token|access[_-]?key|private[_-]?key)s?["']?\s*[=:]\s*["']?)
    |(?i:[_-]keys?=["']?)
    |(?i:--(?:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+)["']?)
)((?:[A-Za-z0-9._~+/=-]|«redacted\ [0-9]+\ chars»)+)"#
        ),
        |m, _, _| {
            // A shorter word after "Bearer" is prose.
            whole(&m[2])
                .filter(|length| *length >= 12 || !m[1].starts_with("Bearer"))
                .map(|length| format!("{}«redacted {length} chars»", &m[1]))
        },
    );
    replace(
        output,
        pattern!(
            r#"(?i)([a-z][a-z0-9+.-]{0,31}://[^\s/:@'"]+:)((?:[^\s@'"«»]|«redacted [0-9]+ chars»)+)@"#
        ),
        |m, _, _| {
            // "//" opens the next URL's authority, not a password.
            whole(&m[2])
                .filter(|_| !m[2].starts_with("//"))
                .map(|length| format!("{}«redacted {length} chars»@", &m[1]))
        },
    )
}

fn token(m: &Captures<'_>, part: usize, suffix: &str) -> String {
    format!("{}{}{suffix}", &m[1], mask(&m[part]))
}

fn quoted(m: &Captures<'_>, suffix: &str) -> Option<String> {
    suffix
        .starts_with(&m[2])
        .then(|| format!("{}{}{}", &m[1], &m[2], mask(&m[3])))
}

fn jwt_spans(input: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let bytes = input.as_bytes();
    let run_end = |at: usize| {
        at + bytes[at..]
            .iter()
            .take_while(|&&ch| ascii_word(ch as char) || ch == b'-')
            .count()
    };
    let mut from = 0;
    std::iter::from_fn(move || {
        while let Some(relative) = input[from..].find("eyJ") {
            let start = from + relative;
            if start > 0 && ascii_word(bytes[start - 1] as char) {
                from = start + 1;
                continue;
            }
            let first = run_end(start);
            from = first;
            if first - start < 11 || bytes.get(first) != Some(&b'.') {
                continue;
            }
            let second = run_end(first + 1);
            if second - first < 9 || bytes.get(second) != Some(&b'.') {
                continue;
            }
            let mut end = run_end(second + 1);
            while end > second + 1 && bytes[end - 1] == b'-' {
                end -= 1;
            }
            if end - second < 9 {
                continue;
            }
            from = end;
            return Some((start, end));
        }
        None
    })
}

fn jwt(input: String) -> String {
    let mut output = String::new();
    let mut carried = 0;
    for (start, end) in jwt_spans(&input) {
        output.push_str(&input[carried..start]);
        output.push_str(&mask(&input[start..end]));
        carried = end;
    }
    if carried == 0 {
        return input;
    }
    output.push_str(&input[carried..]);
    output
}

macro_rules! provider_patterns {
    ($([$($lead:literal),+], $tail:literal, $exact:literal),+ $(,)?) => {
        #[cfg(unix)]
        pub const PROVIDER_PREFIXES: &[&str] = &[$($($lead,)+)+ "eyJ", "ya29."];

        static PROVIDER_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
            vec![$({
                let leads = [$($lead),+].map(regex::escape).join("|");
                let exact = if $exact { "(?P<exact>)" } else { "" };
                Regex::new(&format!(r"(?-u:\b)(?:{leads}){}{exact}", $tail))
                    .expect("provider credential pattern")
            }),+]
        });
    };
}

provider_patterns! {
    ["omd_", "omg_"], "[A-Za-z0-9_-]{43}", true,
    ["sk-"], "(?:ant-|proj-|live-|test-)?[A-Za-z0-9_-]{16,}", false,
    ["sk_live_", "sk_test_", "rk_live_", "rk_test_"], "[A-Za-z0-9]{16,}", false,
    ["xai-"], "[A-Za-z0-9_-]{20,}", false,
    ["gsk_"], "[A-Za-z0-9]{40,}", false,
    ["csk-"], "[A-Za-z0-9]{32,}", false,
    ["LLM|"], r"[0-9]{6,}\|[A-Za-z0-9_-]{16,}", false,
    ["hf_"], "[A-Za-z0-9]{30,}", false,
    ["pypi-AgE"], "[A-Za-z0-9_-]{82,}", false,
    ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"], "[A-Za-z0-9]{20,}", false,
    ["github_pat_"], "[A-Za-z0-9_]{20,}", false,
    ["glpat-", "gldt-", "glrt-", "glrtr-"], r"[A-Za-z0-9_-]{20,}(?:\.[A-Za-z0-9_-]+)*", false,
    ["xoxa-", "xoxb-", "xoxo-", "xoxp-", "xoxs-", "xoxr-"], "[A-Za-z0-9-]{20,}", false,
    ["xapp-"], "[0-9]-[A-Za-z0-9-]{20,}", false,
    ["AKIA", "ASIA"], r"[0-9A-Z]{16}(?-u:\b)", false,
    ["AIza"], "[0-9A-Za-z_-]{30,}", false,
    ["npm_"], "[A-Za-z0-9]{20,}", false,
    ["ntn_"], "[A-Za-z0-9]{46}", true,
    ["pplx-"], "[A-Za-z0-9]{48}", true,
    ["whsec_"], "[A-Za-z0-9_-]{20,}", false,
    ["SG."], r"[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}", true,
    ["bak_"], "[A-Za-z0-9_-]{20,}", false,
}

// https://github.com/milind-soni/OpenMausBot/commit/40ce3988
fn google() -> &'static Regex {
    pattern!(r"(?-u:\b)ya29\.[A-Za-z0-9_.+=/-]{20,}")
}

/// Security invariant: where another shape touches a Google token, one mask takes both and all of
/// the value in front, since a second mask would split the value and leave the rest of it.
fn mask_glued_google(input: String) -> String {
    let tokens: Vec<_> = google().find_iter(&input).map(|m| m.range()).collect();
    if tokens.is_empty() {
        return input;
    }
    let others: Vec<_> = shape_matches(&input)
        .chain(jwt_spans(&input).map(|(start, end)| start..end))
        .collect();
    let mut output = String::new();
    let mut carried = 0;
    for token in tokens {
        let mut glued = others
            .iter()
            .filter(|other| other.start < token.end && token.start < other.end)
            .peekable();
        if glued.peek().is_none() {
            continue;
        }
        let in_value = |ch: char| ascii_word(ch) || "._~+/-".contains(ch);
        let value_start = input[..token.start].trim_end_matches(in_value).len();
        let (start, end) = glued.fold((value_start, token.end), |(start, end), other| {
            (start.min(other.start), end.max(other.end))
        });
        let start = start.max(carried);
        if start >= end {
            continue;
        }
        output.push_str(&input[carried..start]);
        output.push_str(&mask(&input[start..end]));
        carried = end;
    }
    output.push_str(&input[carried..]);
    output
}

fn any_provider_match_at_word_start(
    input: &str,
) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    shape_matches(input).chain(google().find_iter(input).map(|m| m.range()))
}

fn shape_matches(input: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    PROVIDER_PATTERNS.iter().flat_map(move |pattern| {
        let mut from = 0;
        std::iter::from_fn(move || {
            while let Some(captures) = pattern.captures_at(input, from) {
                let matched = captures.get(0).expect("whole credential match");
                if prefix_matches(&captures, &input[matched.end()..]) {
                    from = matched.end();
                    return Some(matched.range());
                }
                from = matched.start() + 1;
            }
            None
        })
    })
}

#[cfg(unix)]
pub fn provider_key_spans(input: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    any_provider_match_at_word_start(input).chain(jwt_spans(input).map(|(start, end)| start..end))
}

fn prefix_matches(captures: &Captures<'_>, suffix: &str) -> bool {
    captures.name("exact").is_none()
        || !suffix
            .chars()
            .next()
            .is_some_and(|ch| ascii_word(ch) || ch == '-')
}

#[cfg(unix)]
pub(crate) fn holds_credential(input: &str) -> bool {
    pem_begin().is_match(input)
        || any_provider_match_at_word_start(input).next().is_some()
        || jwt_spans(input).next().is_some()
}

pub fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "api_key",
        "authorization",
    ]
    .iter()
    .any(|part| name.contains(part))
        || matches!(name.rsplit(['_', '.', '-']).next(), Some("key" | "keys"))
        || matches!(name.as_str(), "omb_gate_upstream" | "omb_remote_mcp_server")
        || name.starts_with("omb_remote_mcp_config_")
}

/// Security invariant: no byte of any held value survives, overlaps included.
fn mask_held(input: &str, held_credentials: &[&str]) -> String {
    let mut spans = Vec::new();
    for credential in held_credentials {
        let Some(first) = credential.chars().next() else {
            continue;
        };
        let mut from = 0;
        while let Some(found) = input[from..].find(credential) {
            let at = from + found;
            spans.push((at, at + credential.len()));
            from = at + first.len_utf8();
        }
    }
    spans.sort_unstable();
    let mut output = String::new();
    let mut masked = 0;
    for (start, end) in spans {
        if start >= masked {
            output.push_str(&input[masked..start]);
            output.push_str("••••••");
        }
        masked = masked.max(end);
    }
    output.push_str(&input[masked..]);
    output
}

pub fn redact(input: &str, held_credentials: &[&str]) -> String {
    redact_with(input, held_credentials, true)
}

/// Whether the only credential `redact` finds is a Google access token, the one shape pinned Node keeps (#9706).
/// Any other shape, even inside a Google token, answers false.
pub fn masks_only_google_tokens(input: &str) -> bool {
    redact_with(input, &[], false) == input && redact_with(input, &[], true) != input
}

fn redact_with(input: &str, held_credentials: &[&str], google_tokens: bool) -> String {
    let mut output = mask_held(input, held_credentials);
    if output.encode_utf16().count() < 8 {
        return output;
    }
    output = pem(output);
    if google_tokens {
        output = mask_glued_google(output);
    }
    for pattern in PROVIDER_PATTERNS.iter() {
        output = replace(output, pattern, |captures, _, suffix| {
            prefix_matches(captures, suffix).then(|| mask(&captures[0]))
        });
    }
    output = jwt(output);
    output = replace(
        output,
        pattern!(r"((?-u:\b)Bearer\s+)([A-Za-z0-9._~+/=-]{12,})"),
        |m, _, _| Some(token(m, 2, "")),
    );
    output = replace(
        output,
        pattern!(
            r#"(?i)((?-u:\b)Authorization["']?\s*[:=]\s*["']?Basic\s+)([A-Za-z0-9+/]{4,}={0,2})"#
        ),
        |m, _, suffix| {
            (!suffix
                .chars()
                .next()
                .is_some_and(|ch| ascii_word(ch) || ".~+/=-".contains(ch)))
            .then(|| token(m, 2, ""))
        },
    );
    output = replace(
        output,
        pattern!(
            r#"(?i)((?:api[_-]?key|apikey|secret|token|password|passwd|authorization|auth[_-]?token|access[_-]?key|private[_-]?key)s?["']?\s*[=:]\s*)(["']?)([A-Za-z0-9._~+/=-]{8,})"#
        ),
        |m, prefix, suffix| {
            if prefix
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric())
            {
                return None;
            }
            quoted(m, suffix)
        },
    );
    output = replace(
        output,
        pattern!(r#"(?i)([_-]key)s?=(["']?)([A-Za-z0-9._~+/=-]+)"#),
        |m, prefix, suffix| {
            if !prefix
                .chars()
                .next_back()
                .is_some_and(|ch| ascii_word(ch) || ch == '-')
            {
                return None;
            }
            // Pinned Node writes this assignment back without the plural "s".
            suffix
                .starts_with(&m[2])
                .then(|| format!("{}={}{}", &m[1], &m[2], mask(&m[3])))
        },
    );
    output = replace(
        output,
        pattern!(
            r#"(?i)(--(?:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+))(["']?)([A-Za-z0-9._~+/=][A-Za-z0-9._~+/=-]*)"#
        ),
        |m, _, suffix| quoted(m, suffix),
    );
    output = replace(
        output,
        pattern!(r#"(?i)([a-z][a-z0-9+.-]{0,31}://[^\s/:@'"]+:)([^\s/@'"«»]+)@"#),
        |m, _, _| Some(token(m, 2, "@")),
    );
    // Last, so that a token inside a value is masked with the whole value.
    if google_tokens {
        output = replace(output, google(), |m, _, _| Some(mask(&m[0])));
    }
    mask_values_whole(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_secrets_outside_the_publication_patterns() {
        let prefix = "A".repeat(140);
        let jwt = format!(
            "eyJ{}.{}.{}",
            "h".repeat(40),
            "p".repeat(12_000),
            "s".repeat(342)
        );
        let cases = [
            (format!("{prefix}_API_KEY=\"abcd1234efgh\""), format!("{prefix}_API_KEY=\"«redacted 12 chars»\"")),
            (format!("{prefix}-key=v4lue"), format!("{prefix}-key=«redacted 5 chars»")),
            (format!("({jwt}--)"), format!("({}--)", mask(&jwt))),
            (format!("x{jwt}"), format!("x{jwt}")),
            ("{\"Authorization\":\"Basic YTpi\"}".into(), "{\"Authorization\":\"Basic «redacted 4 chars»\"}".into()),
            ("Authorization: Basic YOUR_CREDENTIALS".into(), "Authorization: Basic YOUR_CREDENTIALS".into()),
            ("--token oops --passwd='short' --password --other-flag".into(), "--token «redacted 4 chars» --passwd='«redacted 5 chars»' --password --other-flag".into()),
            ("postgres://admin:hunter2pass@db.example.test/app".into(), "postgres://admin:«redacted 11 chars»@db.example.test/app".into()),
            ("https://acme.orgpostgres://admin:hunter2pass@db.example.test/app".into(), "https://acme.orgpostgres://admin:«redacted 11 chars»@db.example.test/app".into()),
            ("-----BEGIN RSA PRIVATE KEY-----\nMIIEsecret22\n-----END RSA PRIVATE KEY-----".into(), "-----BEGIN RSA PRIVATE KEY-----\n«redacted 12 chars»\n-----END RSA PRIVATE KEY-----".into()),
            ("-----BEGIN PRIVATE KEY-----\nMIIEnoend".into(), "-----BEGIN PRIVATE KEY-----\nMIIEnoend".into()),
            ("Bearer pre.sk-proj-abc123def456ghi789.post".into(), format!("Bearer {}", mask("pre.sk-proj-abc123def456ghi789.post"))),
            (format!("Bearer x.{jwt}.y"), format!("Bearer {}", mask(&format!("x.{jwt}.y")))),
        ];
        for (input, expected) in cases {
            assert_eq!(redact(&input, &[]), expected);
            assert_eq!(redact(&expected, &[]), expected);
        }
        assert_eq!(redact("code 7f2", &["7f2"]), "code ••••••");
    }

    /// Fixed outputs for the boundaries cargo-mutants found unpinned without the Node oracle: the JWT segment
    /// lengths, Google tokens glued to another shape, and the `-key=` lead.
    #[test]
    fn pins_the_jwt_glued_google_and_key_lead_boundaries() {
        let r = |input: &str| redact(input, &[]);
        let jwt = "eyJabcdefgh.12345678.12345678";
        for (input, expected) in [
            // The head needs 11 characters and each later segment 8 after its dot.
            ("a eyJabcdefg.12345678.12345678 b".to_owned(), None),
            (format!("a {jwt} b"), Some(format!("a {} b", mask(jwt)))),
            ("a eyJabcdefgh.1234567.12345678 b".to_owned(), None),
            ("a eyJabcdefgh.12345678.1234567 b".to_owned(), None),
            // Trailing dashes are not part of the signature and do not count toward it.
            ("a eyJabcdefgh.12345678.1234567- b".to_owned(), None),
            (format!("a {jwt}-- b"), Some(format!("a {}-- b", mask(jwt)))),
            ("a eyJabcdefgh.12345678.-------- b".to_owned(), None),
        ] {
            assert_eq!(
                r(&input),
                expected.unwrap_or_else(|| input.clone()),
                "{input}"
            );
        }

        let google = "ya29.a0AfH6SMsynthetic-token-value-1234567890";
        let glued = "ya29.a0AfH6SMsynthetic-sk-ant-api03-abcdefghijklmnopqrstuv";
        let other_glued = "ya29.b0AfH6SMsynthetic-sk-ant-api03-zyxwvutsrqponmlkjihg";
        let key = "sk-ant-api03-abcdefghijklmnopqrstuv";
        for (input, expected) in [
            // A shape inside a Google token: one mask, with the value in front of the token.
            (format!("x {glued} y"), format!("x {} y", mask(glued))),
            (format!("x pre.{glued} y"), format!("x {} y", mask(&format!("pre.{glued}")))),
            (
                format!("x {glued} {other_glued} y"),
                format!("x {} {} y", mask(glued), mask(other_glued)),
            ),
            // A shape that only touches the token's edge is masked on its own.
            (format!("x {key} {google} y"), format!("x {} {} y", mask(key), mask(google))),
            (format!("x {key}.{google} y"), format!("x {}.{} y", mask(key), mask(google))),
            (
                "x ya29.a0AfH6SMsyntheticAAAAAAAAsk-proj-abcdefghijklmnopya29.BBBBBBBBBBBBBBBBBBBBBBBB y".to_owned(),
                format!(
                    "x {} y",
                    mask("ya29.a0AfH6SMsyntheticAAAAAAAAsk-proj-abcdefghijklmnopya29.BBBBBBBBBBBBBBBBBBBBBBBB")
                ),
            ),
        ] {
            assert_eq!(r(&input), expected, "{input}");
        }

        // Text under eight UTF-16 units is returned as it is; from eight on it is checked.
        assert_eq!(r("a-key=x"), "a-key=x");
        assert_eq!(r("a-key=xy"), format!("a-key={}", mask("xy")));

        // A `-key=` assignment counts only after a word character or a dash.
        assert_eq!(r("a -key=abcdefgh"), "a -key=abcdefgh");
        assert_eq!(r("a--key=abcdefgh"), format!("a--key={}", mask("abcdefgh")));
    }

    #[cfg(unix)]
    #[test]
    fn a_credential_shape_or_secret_name_is_recognised_on_its_own() {
        for (value, holds) in [
            ("plain text", false),
            ("-----BEGIN RSA PRIVATE KEY-----", true),
            ("sk-ant-api03-abcdefghijklmnopqrstuv", true),
            ("ya29.a0AfH6SMsynthetic-token-value-1234567890", true),
            ("eyJabcdefgh.12345678.12345678", true),
            ("eyJabcdefgh.1234567.12345678", false),
        ] {
            assert_eq!(holds_credential(value), holds, "{value}");
        }
        for (name, secret) in [
            ("X-Api-Key", true),
            ("ssh.keys", true),
            ("OMB_GATE_UPSTREAM", true),
            ("omb_remote_mcp_server", true),
            ("OMB_REMOTE_MCP_CONFIG_github", true),
            ("Authorization", true),
            ("monkey", false),
            ("keyboard", false),
            ("omb_remote_mcp", false),
            ("content-type", false),
        ] {
            assert_eq!(secret_name(name), secret, "{name}");
        }
    }

    #[test]
    fn scales_on_the_inputs_that_used_to_stall_the_node_server() {
        let started = std::time::Instant::now();
        for input in [
            "ab-".repeat(350_000),
            "a-key".repeat(200_000),
            format!("-eyJ{}", "a".repeat(30)).repeat(32_000),
            "fixtures/key.pem:-----BEGIN RSA PRIVATE KEY-----\n".repeat(42_000),
            format!("{}://", "a".repeat(1_048_576)),
        ] {
            assert_eq!(redact(&input, &[]), input);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
