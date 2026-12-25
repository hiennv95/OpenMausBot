//! Privacy invariant: the hashed signature is the only form of a failure that may ever leave the machine; the
//! normalized title stays local because it can still hold a name the person typed.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const MAX_TEXT: usize = 240;
const MAX_TITLE: usize = 160;
pub const HARNESS_NOTICE: &str = "harness_notice";

/// JavaScript's `\s`, which is not Rust's: it holds U+FEFF and not U+0085.
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
const WORD: &str = "A-Za-z0-9_";

pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn pattern(text: &str) -> Regex {
    let text = text.replace("{S}", JS_SPACE).replace("{W}", WORD);
    Regex::new(&text).unwrap_or_else(|error| panic!("sentinel pattern {text}: {error}"))
}

struct Patterns {
    url: Regex,
    email: Regex,
    windows_path: Regex,
    path: Regex,
    uuid: Regex,
    hex: Regex,
    prefixed: Regex,
    number: Regex,
    spaces: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    url: pattern(r"(?-u:\b)[A-Za-z][A-Za-z0-9+.-]*://[^{S}]+"),
    email: pattern(r"(?-u:\b)[{W}.+-]+@[{W}-]+(?:\.[{W}-]+)+(?-u:\b)"),
    windows_path: pattern(r"(?-u:\b)[A-Za-z]:\\[^{S}:]+"),
    path: pattern(r#"(?:~|\.{1,2})?(?:/[^{S}/:'",)]+)+/?"#),
    uuid: pattern(
        r"(?-u:\b)[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}(?-u:\b)",
    ),
    hex: pattern(r"(?-u:\b)[0-9A-Fa-f]{8,}(?-u:\b)"),
    prefixed: pattern(r"(?-u:\b)[A-Za-z]{1,6}[_-][{W}-]{4,}(?-u:\b)"),
    number: pattern(r"(?-u:\b)[0-9]+(?:[.,:][0-9]+)*(?-u:\b)"),
    spaces: pattern(r"[{S}]+"),
});

/// JavaScript's `replace` of a pattern with lookaheads: a start whose check fails is passed over, and the search goes
/// on from the next character, inside what the pattern alone would have taken.
fn replace_checked(text: &str, re: &Regex, with: &str, check: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    let mut from = 0;
    while let Some(found) = re.find_at(text, from) {
        if check(found.as_str()) {
            out.push_str(&text[kept..found.start()]);
            out.push_str(with);
            kept = found.end();
            from = found.end();
        } else {
            from = found.start()
                + text[found.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }
        if from > text.len() {
            break;
        }
    }
    out.push_str(&text[kept..]);
    out
}

/// `"…"`, `` `…` `` and a `'…'` with no word character just outside, without a line break inside.
fn replace_quotes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let closing = |start: usize, quote: char| {
        chars[start + 1..]
            .iter()
            .position(|&c| c == quote || c == '\n')
            .map(|at| start + 1 + at)
            .filter(|&end| chars[end] == quote)
    };
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let end = match chars[at] {
            quote @ ('"' | '`') => closing(at, quote),
            '\'' if at == 0 || !is_word(chars[at - 1]) => closing(at, '\'')
                .filter(|&end| chars.get(end + 1).is_none_or(|&next| !is_word(next))),
            _ => None,
        };
        if let Some(end) = end {
            out.push_str("<q>");
            at = end + 1;
        } else {
            out.push(chars[at]);
            at += 1;
        }
    }
    out
}

/// `String.prototype.slice(0, units)`: a cut inside a surrogate pair leaves U+FFFD, as a hash of it reads.
pub fn slice_units(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > units {
            if used < units {
                out.push('\u{FFFD}');
            }
            break;
        }
        used += width;
        out.push(c);
    }
    out
}

pub fn normalize_signature_text(text: &str) -> String {
    let p = &*PATTERNS;
    let text = replace_quotes(text);
    let text = p.url.replace_all(&text, "<url>");
    let text = p.email.replace_all(&text, "<email>");
    let text = p.windows_path.replace_all(&text, "<path>");
    let text = p.path.replace_all(&text, "<path>");
    let text = p.uuid.replace_all(&text, "<id>");
    let text = replace_checked(&text, &p.hex, "<id>", |run| {
        run.bytes().any(|b| b.is_ascii_digit()) && run.bytes().any(|b| b.is_ascii_alphabetic())
    });
    let text = replace_checked(&text, &p.prefixed, "<id>", |run| {
        let rest = run.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        rest.bytes().skip(1).any(|b| b.is_ascii_digit())
    });
    let text = p.number.replace_all(&text, "<n>");
    let text = p.spaces.replace_all(&text, " ");
    slice_units(text.trim_matches(is_js_space), MAX_TEXT)
}

pub fn cap_title(title: &str) -> String {
    slice_units(title, MAX_TITLE)
}

static SHELL_ERROR_CLASSES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\btimed?[ -]?out\b|\btimeout\b", "timed out"),
        (
            r"command not found|is not recognized as an internal or external command",
            "command not found",
        ),
        (r"syntax error|unexpected token|unexpected EOF|parse error", "syntax error"),
        (r"no such file or directory|\bENOENT\b|cannot find the path", "no such file"),
        (r"permission denied|\bEACCES\b", "permission denied"),
        (r"operation not permitted|\bEPERM\b", "operation not permitted"),
        (
            r"connection refused|could not resolve host|network is unreachable|\bECONNREFUSED\b|\bENOTFOUND\b",
            "network error",
        ),
        (r"out of memory|cannot allocate memory|\bENOMEM\b", "out of memory"),
        (r"\bkilled\b|\bSIGKILL\b|\bSIGTERM\b|terminated by signal", "killed"),
        (r"user (?:rejected|denied|doesn't want)|was denied|not allowed", "denied"),
    ]
    .into_iter()
    .map(|(text, class)| (pattern(&format!("(?i-u:{text})")), class))
    .collect()
});
static EXIT_CODE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i-u:\bexit(?:ed with)?(?: code| status)?)[{S}]*[:=]?[{S}]*(-?[0-9]+)")
});

pub struct FailureKey {
    pub key: String,
    pub title: String,
}

pub fn failure_key(tool: &str, text: &str) -> FailureKey {
    if tool_origin(tool) == Origin::Shell {
        let class = SHELL_ERROR_CLASSES
            .iter()
            .find(|(re, _)| re.is_match(text))
            .map(|(_, class)| *class);
        // a timeout's exit code is whichever signal stopped it
        let code = if class == Some("timed out") {
            None
        } else {
            EXIT_CODE
                .captures(text)
                .and_then(|found| found.get(1))
                .map(|code| code.as_str().to_owned())
        };
        let exit = code.as_ref().map(|code| format!("exit {code}"));
        let named = class.or(code.is_none().then_some("failed"));
        let title = [exit.as_deref(), named]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(": ");
        return FailureKey {
            key: format!("{}\n{}", code.as_deref().unwrap_or(""), class.unwrap_or("")),
            title: cap_title(&title),
        };
    }
    let normalized = normalize_signature_text(text);
    let title = cap_title(&normalized);
    FailureKey {
        title: if title.is_empty() {
            "failed".to_owned()
        } else {
            title
        },
        key: normalized,
    }
}

pub fn signature_of(kind: &str, parts: &[Option<&str>]) -> String {
    let joined = parts
        .iter()
        .map(|part| part.unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let hash = Sha256::digest(joined.as_bytes());
    let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{kind}:{hex}")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Harness,
    External,
    Shell,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Harness => "harness",
            Self::External => "external",
            Self::Shell => "shell",
        }
    }
}

/// Reserved: people cannot name their own MCP servers after these.
const HARNESS_SERVERS: [&str; 11] = [
    "ogb",
    "computer",
    "agents",
    "composio",
    "data",
    "browser",
    "phone",
    "dweb",
    "openmausbot",
    "openmausbot_connectors",
    "openmausbot_phone",
];
const SHELL_TOOLS: [&str; 7] = [
    "bash",
    "shell",
    "exec",
    "exec_command",
    "local_shell",
    "run_command",
    "terminal",
];

pub fn tool_origin(tool: &str) -> Origin {
    if tool == HARNESS_NOTICE {
        return Origin::Harness;
    }
    if let Some(rest) = tool.strip_prefix("mcp__")
        && let Some(end) = rest.get(1..).and_then(|tail| tail.find("__"))
    {
        return if HARNESS_SERVERS.contains(&&rest[..end + 1]) {
            Origin::Harness
        } else {
            Origin::External
        };
    }
    if SHELL_TOOLS.contains(&js_lower(tool).as_str()) {
        Origin::Shell
    } else {
        Origin::External
    }
}

/// `toLowerCase` only matters here for names that could equal an ASCII shell tool.
fn js_lower(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .collect::<String>()
}

/// Anything but one word is a sentence the harness wrote, which can carry a bot's name and is never kept as the tool.
pub fn is_tool_identifier(name: &str) -> bool {
    let units = name.encode_utf16().count();
    (1..=128).contains(&units)
        && name
            .chars()
            .all(|c| is_word(c) || matches!(c, '.' | ':' | '/' | '-'))
}

/// The English of `src/locales/en.json`: the CLI never loads the other language packs.
const HELD_MEMBER: &str = "{bot} is held (stopped by you) — @mention it or say resume";
const TURN_STALLED_ONE: &str =
    "{bot}'s room turn made no progress for {count} minute and was stopped";
const TURN_STALLED_MANY: &str =
    "{bot}'s room turn made no progress for {count} minutes and was stopped";

fn line_matcher(template: &str) -> Regex {
    let names = Regex::new(r"\{[A-Za-z0-9_]+\}").expect("name pattern");
    let words: Vec<String> = names.split(template).map(regex::escape).collect();
    Regex::new(&format!(r"\A{}\z", words.join(r"[\s\S]+"))).expect("server line pattern")
}

static HELD: LazyLock<Regex> = LazyLock::new(|| line_matcher(HELD_MEMBER));
static STALLED: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        line_matcher(TURN_STALLED_ONE),
        line_matcher(TURN_STALLED_MANY),
    ]
});
static TURN_TIMEOUT_NOTICE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u:\b(?:exceeded|made no progress for) [0-9]+ minutes?\b)"));

pub fn is_held_member_line(text: &str) -> bool {
    HELD.is_match(text)
}

pub fn is_turn_timeout_notice(text: &str) -> bool {
    TURN_TIMEOUT_NOTICE.is_match(text) || STALLED.iter().any(|re| re.is_match(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_text_matches_node_normalization() {
        assert_eq!(
            normalize_signature_text(r#"open "a.txt" at /Users/x/a.ts: can't read 'Acme' `ls`"#),
            "open <q> at <path>: can't read <q> <q>"
        );
        assert_eq!(
            normalize_signature_text(
                "fetch https://x.y/z failed for a@b.co id 0f3a9c2e11 tu-123-4 bx_9f2c line 12.5"
            ),
            "fetch <url> failed for <email> id <id> <id> <id> line <n>"
        );
        assert_eq!(
            normalize_signature_text("deadbeefcafe abcdefgh 12345678"),
            "deadbeefcafe abcdefgh <n>"
        );
        assert_eq!(
            normalize_signature_text("C:\\x\\y.txt\u{FEFF} 550e8400-e29b-41d4-a716-446655440000"),
            "<path> <id>"
        );
        assert_eq!(
            normalize_signature_text("Kelvin \u{212A}illed"),
            "Kelvin \u{212A}illed"
        );
    }

    #[test]
    fn shell_failures_group_by_class_and_exit_code() {
        let key = failure_key("Bash", "Exit code 127\nfoo: command not found");
        assert_eq!(key.title, "exit 127: command not found");
        assert_eq!(
            failure_key("bash", "Timed out after 120s exit 143").title,
            "timed out"
        );
        assert_eq!(failure_key("exec", "nothing").title, "failed");
        assert_eq!(failure_key("exec", "exit status: 2").title, "exit 2");
    }

    #[test]
    fn origins_and_lines() {
        assert_eq!(tool_origin("mcp__computer__click"), Origin::Harness);
        assert_eq!(tool_origin("mcp__github__issue"), Origin::External);
        assert_eq!(tool_origin("mcp____x"), Origin::External);
        assert!(is_turn_timeout_notice(
            "Editor's room turn made no progress for 3 minutes and was stopped"
        ));
        assert!(is_held_member_line(
            "Ann is held (stopped by you) — @mention it or say resume"
        ));
        assert_eq!(signature_of("cost", &[None]).len(), "cost:".len() + 16);
        assert_eq!(slice_units("a\u{1F600}", 2), "a\u{FFFD}");
    }
}
