use regex::{Captures, Regex};
use serde::Serialize;
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};

macro_rules! pattern {
    ($value:expr) => {{
        static PATTERN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($value).expect("scrub regex"));
        &*PATTERN
    }};
}

mod credentials;
#[cfg(unix)]
pub(crate) use credentials::holds_credential;
pub use credentials::masks_only_google_tokens;
#[cfg(any(unix, feature = "contract-fixture"))]
pub use credentials::redact as redact_credentials;
pub use credentials::secret_name;
#[cfg(unix)]
pub use credentials::{PROVIDER_PREFIXES, provider_key_spans};

pub struct TemplatePrivacy<'a> {
    names: Names,
    held_credentials: &'a [&'a str],
    scrubber: Scrubber,
    redacted_fields: usize,
    contains_credential: bool,
}

impl<'a> TemplatePrivacy<'a> {
    pub fn new<'name>(
        names: impl IntoIterator<Item = &'name str>,
        credit: &str,
        held_credentials: &'a [&'a str],
    ) -> Self {
        Self {
            names: Names::from_candidates(names, credit),
            held_credentials,
            scrubber: Scrubber::default(),
            redacted_fields: 0,
            contains_credential: false,
        }
    }

    pub fn field(&mut self, input: &str) -> String {
        let input = visible_text(input);
        if !self.contains_credential {
            let mut check = Scrubber::default();
            check.secrets(input.as_ref().to_owned());
            self.contains_credential = !check.secrets.is_empty();
        }
        let redacted = credentials::redact(&input, self.held_credentials);
        self.redacted_fields += usize::from(input.as_ref() != redacted);
        self.scrubber.visible(redacted, &self.names)
    }

    pub fn counts(&self) -> Counts {
        self.scrubber.counts()
    }

    pub fn redacted_fields(&self) -> usize {
        self.redacted_fields
    }

    pub fn contains_credential(&self) -> bool {
        self.contains_credential || !self.scrubber.secrets.is_empty()
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct Counts {
    pub paths: usize,
    pub emails: usize,
    pub phones: usize,
    pub names: usize,
    pub secrets: usize,
}

#[derive(Default)]
struct Scrubber {
    paths: HashSet<String>,
    emails: HashSet<String>,
    phones: HashSet<String>,
    names: HashSet<String>,
    secrets: HashSet<String>,
}

fn replace(
    input: String,
    pattern: &Regex,
    mut replacement: impl FnMut(&Captures<'_>, &str, &str) -> Option<String>,
) -> String {
    let mut output = String::new();
    let (mut carried, mut next) = (0, 0);
    while let Some(captures) = pattern.captures_at(&input, next) {
        let span = captures.get(0).expect("complete match");
        let prefix = &input[..span.start()];
        let suffix = &input[span.end()..];
        if let Some(value) = replacement(&captures, prefix, suffix) {
            output.push_str(&input[carried..span.start()]);
            output.push_str(&value);
            carried = span.end();
            next = carried;
        } else {
            next = span.start()
                + span
                    .as_str()
                    .chars()
                    .next()
                    .expect("nonempty pattern")
                    .len_utf8();
        }
    }
    if carried == 0 {
        return input;
    }
    output.push_str(&input[carried..]);
    output
}

fn remember(found: &mut HashSet<String>, key: impl Into<String>, mark: &str) -> String {
    found.insert(key.into());
    mark.to_owned()
}

fn ascii_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn new_path(prefix: &str) -> bool {
    prefix.ends_with("file://")
        || !prefix
            .chars()
            .next_back()
            .is_some_and(|ch| ascii_word(ch) || ".~-/\\".contains(ch))
}

const SEP: &str = r"(?:\\{1,2}|/)";
const SEG: &str = r#"[^ \t\r\n\s\\/'"<>()\[\]{}|,;:*?\x60]+"#;
const WIN_WORDS: &str = r"[A-Za-z0-9._-]{1,32}(?: [A-Z][A-Za-z0-9._-]{0,31}){1,2}";
const WIN_WORD: &str = r"[A-Za-z0-9._-]{0,63}[A-Za-z0-9_-]";
const SHARED_HOMES: [&str; 3] = ["shared", "linuxbrew", "guest"];

fn home(found: &mut HashSet<String>, matched: &str, name: &str, windows: bool) -> Option<String> {
    let name = name.replace("%20", " ").to_ascii_lowercase();
    let name = name.trim();
    if SHARED_HOMES.contains(&name) || (windows && matches!(name, "public" | "default")) {
        return None;
    }
    Some(remember(found, matched, "~"))
}

fn windows_home(found: &mut HashSet<String>, m: &Captures<'_>, suffix: &str) -> Option<String> {
    let name = &m[1];
    let (name, tail) = if !suffix.starts_with(['\\', '/']) {
        name.find(' ')
            .map_or((name, ""), |space| name.split_at(space))
    } else {
        (name, "")
    };
    if tail.is_empty()
        && suffix
            .chars()
            .next()
            .is_some_and(|ch| ascii_word(ch) || ch == '-')
    {
        return None;
    }
    let path = &m[0][..m[0].len() - tail.len()];
    home(found, path, name, true).map(|mark| mark + tail)
}

fn visible_text(input: &str) -> Cow<'_, str> {
    let hidden = |ch| {
        matches!(ch, '\x00'..='\x08' | '\x0b'..='\x0c' | '\x0e'..='\x1f' |
                '\x7f'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if let Some(start) = input.find(hidden) {
        let mut visible = String::with_capacity(input.len());
        visible.push_str(&input[..start]);
        visible.extend(input[start..].chars().filter(|ch| !hidden(*ch)));
        Cow::Owned(visible)
    } else {
        Cow::Borrowed(input)
    }
}

impl Scrubber {
    fn counts(&self) -> Counts {
        Counts {
            paths: self.paths.len(),
            emails: self.emails.len(),
            phones: self.phones.len(),
            names: self.names.len(),
            secrets: self.secrets.len(),
        }
    }

    fn visible(&mut self, text: String, names: &Names) -> String {
        let output = self.secrets(text);
        let output = self.paths(output);
        let mut output = self.contacts(output);
        if !pattern!(r"^[a-z0-9][a-z0-9_-]{0,63}$").is_match(&output) {
            for name in &names.0 {
                output = replace(output, &name.pattern, |_, prefix, suffix| {
                    let identifier = |ch: char| {
                        let mut buffer = [0; 4];
                        pattern!(r"^[\p{L}\p{N}_-]$").is_match(ch.encode_utf8(&mut buffer))
                    };
                    let before = prefix.chars().next_back();
                    let after = suffix.chars().next();
                    if after.is_some_and(identifier) {
                        return None;
                    }
                    let handle = before.is_some_and(|ch| "@~/\\".contains(ch));
                    let folder = !before.is_some_and(identifier)
                        && after.is_some_and(|ch| "/\\@".contains(ch));
                    (if name.full {
                        !before.is_some_and(identifier)
                    } else {
                        handle || folder
                    })
                    .then(|| remember(&mut self.names, name.key.as_str(), "<name>"))
                });
            }
        }
        output
    }

    fn secrets(&mut self, input: String) -> String {
        let credentials = pattern!(concat!(
            r"-----BEGIN [A-Z ]{0,40}PRIVATE KEY-----(?:\r?\n[A-Za-z0-9+/=]{16,})*(?:\r?\n-----END [A-Z ]{0,40}PRIVATE KEY-----)?",
            r"|(?-u:\b)(?:sk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_-]{16,}|(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
            r"|(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|gl(?:pat|dt|rt)-[A-Za-z0-9_-]{20,}",
            r"|xox[abposr]-[A-Za-z0-9-]{10,}|xapp-[0-9]-[A-Za-z0-9-]{20,}|(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)",
            r"|AIza[0-9A-Za-z_-]{30,}|xai-[A-Za-z0-9_-]{20,}|gsk_[A-Za-z0-9]{40,}|hf_[A-Za-z0-9]{30,}|npm_[A-Za-z0-9]{30,}",
            r"|whsec_[A-Za-z0-9_-]{20,}|(?P<pair>om[dg]_[A-Za-z0-9_-]{43,})|bak_[A-Za-z0-9_-]{20,})"
        ));
        let output = replace(input, credentials, |m, _, _| {
            if m.name("pair").is_some() && m[0].len() != 47 {
                return None;
            }
            Some(remember(&mut self.secrets, &m[0], "<secret>"))
        });
        replace(
            output,
            pattern!(r"(?-u:\b)(Bearer\s+)([A-Za-z0-9._~+/=-]{20,})"),
            |m, _, _| {
                (m[2].bytes().any(|b| b.is_ascii_digit())
                    && m[2].bytes().any(|b| b.is_ascii_alphabetic()))
                .then(|| {
                    format!(
                        "{}{}",
                        &m[1],
                        remember(&mut self.secrets, &m[2], "<secret>")
                    )
                })
            },
        )
    }

    fn paths(&mut self, input: String) -> String {
        let workspace = pattern!(&format!(
            r"(?P<base>(?:[A-Za-z]:{SEP}[Uu]sers{SEP}(?:{WIN_WORDS}|{WIN_WORD})|~|\$HOME|%USERPROFILE%|[A-Za-z]:)?(?:{SEP}{SEG}){{0,8}}?)?{SEP}\.openmausbot[A-Za-z0-9._-]*(?:{SEP}{SEG}){{0,3}}?{SEP}(?:task-workspaces{SEP}[A-Za-z0-9_-]+(?:{SEP}[A-Za-z0-9_-]{{8,}})?|workspaces{SEP}[A-Za-z0-9_-]+)"
        ));
        let output = replace(input, workspace, |m, prefix, _| {
            (m.name("base").is_none_or(|base| base.is_empty()) || new_path(prefix))
                .then(|| remember(&mut self.paths, &m[0], "<workspace>"))
        });
        let output = replace(
            output,
            pattern!(
                r"(?i)(?:[a-z]%3a)?%(?:2f|5c)(?:Users|home)%(?:2f|5c)((?:[a-z0-9._-]|%20){1,64})"
            ),
            |m, _, suffix| {
                if suffix
                    .as_bytes()
                    .first()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(ch))
                    || (suffix.starts_with('%')
                        && !suffix.get(..3).is_some_and(|code| {
                            code.eq_ignore_ascii_case("%2f") || code.eq_ignore_ascii_case("%5c")
                        }))
                {
                    return None;
                }
                home(&mut self.paths, &m[0], &m[1], true)
            },
        );
        let unc = pattern!(&format!(
            r"(?i:\\{{2,4}}[A-Za-z0-9.$_-]{{1,64}}\\{{1,2}}(?:[A-Za-z0-9._$-]{{1,64}}\\{{1,2}})?(?:Users|home))\\{{1,2}}({WIN_WORDS}|{WIN_WORD})"
        ));
        let win = pattern!(&format!(
            r"[A-Za-z]:{SEP}[Uu]sers{SEP}({WIN_WORDS}|{WIN_WORD})"
        ));
        let output = replace(output, unc, |m, prefix, suffix| {
            if prefix
                .chars()
                .next_back()
                .is_some_and(|ch| ascii_word(ch) || ch == '\\')
            {
                return None;
            }
            windows_home(&mut self.paths, m, suffix)
        });
        let output = replace(output, win, |m, prefix, suffix| {
            if prefix.chars().next_back().is_some_and(ascii_word) {
                return None;
            }
            windows_home(&mut self.paths, m, suffix)
        });
        replace(
            output,
            pattern!(
                r#"(?:/Volumes/[^/\r\n'"<>\x60]{1,64}|/mnt/[A-Za-z])?/(?:Users|home)/((?:[A-Za-z0-9._-]|%20){0,63}[A-Za-z0-9_-])"#
            ),
            |m, prefix, suffix| {
                if !new_path(prefix)
                    || suffix.starts_with("%20")
                    || suffix
                        .chars()
                        .next()
                        .is_some_and(|ch| ascii_word(ch) || ch == '-')
                {
                    return None;
                }
                home(&mut self.paths, &m[0], &m[1], false)
            },
        )
    }

    fn contacts(&mut self, input: String) -> String {
        let mut output = replace(
            input,
            pattern!(
                r"([\p{L}\p{N}._+-]{1,64}?)(?:@|＠|%40)((?:[\p{L}\p{N}-]{1,63}\.)+(\p{L}{2,24}))"
            ),
            |m, prefix, suffix| {
                if prefix.chars().next_back().is_some_and(|ch| {
                    pattern!(r"[\p{L}\p{N}._%+-]").is_match(ch.encode_utf8(&mut [0; 4]))
                }) || pattern!(r"^(?:[\p{L}\p{N}-]|\.[\p{L}\p{N}])").is_match(suffix)
                {
                    return None;
                }
                let user = m[1].to_lowercase();
                let host = m[2].to_lowercase();
                let extension = m[3].to_ascii_lowercase();
                let files = " png jpg jpeg gif svg webp ico bmp pdf js mjs cjs ts tsx jsx css scss json md py rb go rs java sh txt htm html xml yml yaml toml lock zip tar gz wasm map ";
                if files.contains(&format!(" {extension} "))
                    || matches!(user.as_str(), "git" | "noreply" | "no-reply")
                    || host.ends_with("noreply.github.com")
                    || pattern!(
                        r"(?:^|\.)example\.(?:com|org|net)$|\.(?:example|test|invalid|localhost)$"
                    )
                    .is_match(&host)
                {
                    return None;
                }
                Some(remember(
                    &mut self.emails,
                    format!("{user}@{host}"),
                    "<email>",
                ))
            },
        );
        for (shape, before, after, minimum) in [
            (
                pattern!(r"\+[0-9]{1,4}(?:[ .-]?\([0-9]{1,4}\))?(?:[ .-][0-9]{1,8}){1,5}"),
                "+/=%.-",
                ".-",
                8,
            ),
            (pattern!(r"\+[0-9]{10,15}"), "+/=%.-", ".-", 10),
            (
                pattern!(r"(?:\([0-9]{3}\)\s?|[0-9]{3}[-.])[0-9]{3}[-.][0-9]{4}"),
                ".+-",
                ".-",
                10,
            ),
            (
                pattern!(r"(?:\(?[2-9][0-9]{2}\)? [0-9]{3} [0-9]{4}|[6-9][0-9]{4} [0-9]{5})"),
                ".+:/-",
                " .:-",
                10,
            ),
            (
                pattern!(r"0[0-9]{2,4}[ -][0-9]{3,4}[ -][0-9]{3,4}"),
                ".+-",
                " .-",
                10,
            ),
        ] {
            output = replace(output, shape, |m, prefix, suffix| {
                if prefix
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ascii_word(ch) || before.contains(ch))
                    || suffix
                        .as_bytes()
                        .first()
                        .is_some_and(|ch| ascii_word(*ch as char))
                    || matches!(suffix.as_bytes(), [punct, digit, ..] if after.as_bytes().contains(punct) && digit.is_ascii_digit())
                {
                    return None;
                }
                let digits: String = m[0].chars().filter(char::is_ascii_digit).collect();
                (minimum..=15)
                    .contains(&digits.len())
                    .then(|| remember(&mut self.phones, digits, "<phone>"))
            });
        }
        output
    }
}

struct Name {
    key: String,
    full: bool,
    pattern: Regex,
}

#[derive(Default)]
struct Names(Vec<Name>);

impl Names {
    fn from_candidates<'a>(candidates: impl IntoIterator<Item = &'a str>, credit: &str) -> Self {
        let key_of = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
        let credit = key_of(credit).to_lowercase();
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        let common = "|root|admin|administrator|user|users|guest|ubuntu|debian|fedora|centos|node|runner|app|apps|home|mac|macbook|owner|default|test|tester|dev|developer|ec2-user|pi|vagrant|docker|omb|mausbot|openmausbot|shared|public|community|work|team|bot|bots|agent|system|linuxbrew|codespace|vscode|coder|jovyan|server|local|cloud|workspace|email|phone|secret|name|person|human|mausbot user|";
        for raw in candidates {
            let name = key_of(raw);
            let key = name.to_lowercase();
            let full = name.contains(' ');
            let length = name.encode_utf16().count();
            if !(if full { 3 } else { 4 }..=64).contains(&length)
                || name.contains(['@', '<', '>'])
                || key == credit
                || (!key.contains('|') && common.contains(&format!("|{key}|")))
                || !pattern!(r"\p{L}").is_match(&name)
                || !seen.insert(key.clone())
            {
                continue;
            }
            let words = name
                .split(' ')
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"\s+");
            names.push((
                length,
                Name {
                    key,
                    full,
                    pattern: Regex::new(&format!("(?i){words}")).expect("escaped name"),
                },
            ));
        }
        names.sort_by(|(len_a, a), (len_b, b)| len_b.cmp(len_a).then_with(|| a.key.cmp(&b.key)));
        Self(names.into_iter().map(|(_, name)| name).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Vector {
        name: String,
        input: String,
        #[serde(default)]
        names: Vec<String>,
        output: String,
        counts: Counts,
    }

    #[test]
    fn upstream_publication_vectors_are_idempotent() {
        let path = crate::test_upstream::root().join("shared/publish-scrub.vectors.json");
        let vectors: Vec<Vector> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for vector in vectors {
            let names = Names::from_candidates(vector.names.iter().map(String::as_str), "");
            let mut scrubber = Scrubber::default();
            let output = scrubber.visible(visible_text(&vector.input).into_owned(), &names);
            assert_eq!(output, vector.output, "{}", vector.name);
            assert_eq!(scrubber.counts(), vector.counts, "{}", vector.name);
            let mut again = Scrubber::default();
            assert_eq!(
                again.visible(output.clone(), &names),
                output,
                "{}",
                vector.name
            );
            assert_eq!(again.counts(), Counts::default(), "{}", vector.name);
        }
    }

    #[test]
    fn publication_fields_remove_credentials_and_count_repeated_people_once() {
        let mut privacy = TemplatePrivacy::new(["Jane Doe"], "", &["7f2"]);
        assert_eq!(
            privacy.field("Jane Doe: /Users/jane/proj and jane@acme.org"),
            "<name>: ~/proj and <email>"
        );
        assert_eq!(
            privacy.field("jane@acme.org calls +1 (415) 555-0132 and says 7f2."),
            "<email> calls <phone> and says ••••••."
        );
        assert_eq!(
            privacy.field("Autho\u{202e}rization: Basic YTpi"),
            "Authorization: Basic «redacted 4 chars»"
        );
        assert_eq!(
            privacy.field("ask with ghp_abcdefghijklmnopqrstuvwxyz"),
            "ask with «redacted 30 chars»"
        );
        assert_eq!(privacy.redacted_fields(), 3);
        assert!(privacy.contains_credential());
        assert_eq!(
            privacy.counts(),
            Counts {
                paths: 1,
                emails: 1,
                phones: 1,
                names: 1,
                secrets: 0
            }
        );
    }

    #[test]
    fn windows_user_is_removed_even_if_prose_looks_like_a_second_name() {
        let mut privacy = TemplatePrivacy::new([], "", &[]);
        let input = r"C:\Users\Jane Doe wrote to \\host\Users\Jane Doe";
        assert_eq!(privacy.field(input), "~ Doe wrote to ~ Doe");
        assert_eq!(privacy.counts().paths, 2);
    }
}
