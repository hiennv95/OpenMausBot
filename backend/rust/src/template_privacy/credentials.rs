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
        #[cfg(feature = "contract-fixture")]
        pub const PROVIDER_PREFIXES: &[&str] = &[$($($lead,)+)+ "eyJ"];

        static PROVIDER_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
            let mut regular = Vec::new();
            let mut exact = Vec::new();
            $(
                let leads = [$($lead),+].map(regex::escape).join("|");
                let pattern = format!("(?:{leads}){}", $tail);
                if $exact {
                    exact.push(pattern);
                } else {
                    regular.push(pattern);
                }
            )+
            let regular = regular.join("|");
            let exact = exact.join("|");
            Regex::new(&format!(r"(?-u:\b)(?:{regular}|(?P<exact>{exact}))"))
                .expect("provider credential pattern")
        });
    };
}

provider_patterns! {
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
    ["whsec_"], "[A-Za-z0-9_-]{20,}", false,
    ["bak_"], "[A-Za-z0-9_-]{20,}", false,
    ["omd_", "omg_"], "[A-Za-z0-9_-]{43}", true,
    ["ntn_"], "[A-Za-z0-9]{46}", true,
    ["pplx-"], "[A-Za-z0-9]{48}", true,
    ["SG."], r"[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}", true,
}

fn credential_prefix() -> &'static Regex {
    &PROVIDER_PATTERN
}

#[cfg(feature = "contract-fixture")]
pub fn provider_key_spans(input: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut from = 0;
    let prefixes = std::iter::from_fn(move || {
        while let Some(captures) = credential_prefix().captures_at(input, from) {
            let matched = captures.get(0).expect("whole credential match");
            if prefix_matches(&captures, &input[matched.end()..]) {
                from = matched.end();
                return Some(matched.range());
            }
            from = matched.start() + 1;
        }
        None
    });
    prefixes.chain(jwt_spans(input).map(|(start, end)| start..end))
}

fn prefix_matches(captures: &Captures<'_>, suffix: &str) -> bool {
    captures.name("exact").is_none()
        || !suffix
            .chars()
            .next()
            .is_some_and(|ch| ascii_word(ch) || ch == '-')
}

#[cfg(unix)]
fn has_credential_prefix(input: &str) -> bool {
    let mut from = 0;
    while let Some(captures) = credential_prefix().captures_at(input, from) {
        let matched = captures.get(0).expect("whole match");
        if prefix_matches(&captures, &input[matched.end()..]) {
            return true;
        }
        from = matched.start() + 1;
    }
    false
}

#[cfg(unix)]
pub(crate) fn holds_credential(input: &str) -> bool {
    pem_begin().is_match(input) || has_credential_prefix(input) || jwt_spans(input).next().is_some()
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

pub fn redact(input: &str, held_credentials: &[&str]) -> String {
    let mut output = input.to_owned();
    for credential in held_credentials
        .iter()
        .copied()
        .filter(|value| !value.is_empty())
    {
        output = output.replace(credential, "••••••");
    }
    if output.encode_utf16().count() < 8 {
        return output;
    }
    output = replace(
        output,
        pattern!(r"((?-u:\b)Bearer\s+)([A-Za-z0-9._~+/=-]{12,})"),
        |m, _, _| Some(token(m, 2, "")),
    );
    output = pem(output);
    output = replace(output, credential_prefix(), |captures, _, suffix| {
        prefix_matches(captures, suffix).then(|| mask(&captures[0]))
    });
    output = jwt(output);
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
        pattern!(r#"(?i)([_-]keys?=)(["']?)([A-Za-z0-9._~+/=-]+)"#),
        |m, prefix, suffix| {
            if !prefix
                .chars()
                .next_back()
                .is_some_and(|ch| ascii_word(ch) || ch == '-')
            {
                return None;
            }
            quoted(m, suffix)
        },
    );
    output = replace(
        output,
        pattern!(
            r#"(?i)(--(?:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+))(["']?)([A-Za-z0-9._~+/=][A-Za-z0-9._~+/=-]*)"#
        ),
        |m, _, suffix| quoted(m, suffix),
    );
    replace(
        output,
        pattern!(r#"(?i)([a-z][a-z0-9+.-]{0,31}://[^\s/:@'"]+:)([^\s/@'"«»]+)@"#),
        |m, _, _| Some(token(m, 2, "@")),
    )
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
