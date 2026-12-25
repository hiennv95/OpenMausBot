//! `linkPlainPaths` of pinned Node (packages/phone-protocol/src/markdown-plain-paths.ts): a file path written in prose
//! or alone in backticks is a link. `PROSE_PATH` uses look-behind, which the `regex` crate lacks, so it is matched by a
//! small backtracking matcher with JavaScript's order of choices. A text node whose search runs over budget yields no
//! path: fewer links than Node, never more.

use super::js_space;
use markdown::mdast::Node;
use regex::Regex;
use std::sync::LazyLock;

const STEP_BUDGET: usize = 2_000_000;
const MAX_PATH_CHARS: usize = 4_096;

/// Link targets that the plain paths under `root` add, in no particular order.
/// Where mdast-util-from-markdown starts a text node: markdown-rs 1.0.0 starts one that opens with a character escape
/// after its backslash, Node at the backslash, and Node's lookbehind reads that backslash.
fn node_start(source: &str, start: usize) -> usize {
    let before = &source.as_bytes()[..start.min(source.len())];
    let backslashes = before
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count();
    let escaped = source
        .as_bytes()
        .get(start)
        .is_some_and(|byte| byte.is_ascii_punctuation());
    if escaped && backslashes % 2 == 1 {
        start - 1
    } else {
        start
    }
}

pub(super) fn targets(root: &Node, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending: Vec<&Node> = vec![root];
    while let Some(node) = pending.pop() {
        let Some(children) = node.children() else {
            continue;
        };
        for child in children {
            match child {
                Node::Link(_)
                | Node::LinkReference(_)
                | Node::Definition(_)
                | Node::Code(_)
                | Node::Html(_)
                | Node::Math(_)
                | Node::InlineMath(_)
                | Node::Image(_)
                | Node::ImageReference(_) => {}
                Node::InlineCode(code) => {
                    let path = super::js_trim(&code.value);
                    if CODE_PATH.is_match(path) {
                        found.push(path.to_owned());
                    }
                }
                Node::Text(text) => {
                    if let Some(position) = text.position.as_ref()
                        && let Some(raw) = source
                            .get(node_start(source, position.start.offset)..position.end.offset)
                    {
                        found.extend(split_text(raw, &text.value));
                    }
                }
                other => pending.push(other),
            }
        }
    }
    found
}

static CODE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let space = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
    Regex::new(&format!(
        r"^(?:/(?:[^{space}/][^/]*/)+[^/]+|[A-Za-z]:\\(?:[^\\]+\\?)+|\\\\[^\\]+(?:\\[^\\]+)+)$"
    ))
    .expect("code path pattern")
});

/// `splitText`: the URL of each path found in the node's source that its decoded value still holds.
fn split_text(raw: &str, value: &str) -> Vec<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut urls = Vec::new();
    let mut cursor = 0usize;
    let mut at = 0usize;
    let mut steps = 0usize;
    while at < chars.len() {
        let found = prose_path_at(&chars, at, &mut steps);
        if steps > STEP_BUDGET {
            return Vec::new();
        }
        let Some(end) = found else {
            at += 1;
            continue;
        };
        let spelled: String = chars[at..end].iter().collect();
        let decoded = unescape(&spelled);
        if let Some(found) = value.get(cursor..).and_then(|rest| rest.find(&decoded)) {
            urls.push(if spelled.starts_with('/') {
                decoded.clone()
            } else {
                spelled
            });
            cursor += found + decoded.len();
        }
        at = end;
    }
    urls
}

/// `raw.replace(/\\([!-/:-@[-`{-~])/g, "$1")`.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn posix_char(c: char) -> bool {
    word(c) || matches!(c, '.' | '@' | '+' | '~' | '-')
}

fn win_part(c: char) -> bool {
    !js_space(c)
        && !matches!(
            c,
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '`' | '(' | ')' | '[' | ']'
        )
}

/// The pieces of `PROSE_PATH`.
#[derive(Clone)]
enum Re {
    Class(fn(char) -> bool),
    Literal(char),
    Seq(Vec<Re>),
    Alt(Vec<Re>),
    Repeat(Box<Re>, usize, usize),
    NotBehind(fn(char) -> bool),
    NotAhead(fn(char) -> bool),
}

fn plus(re: Re) -> Re {
    Re::Repeat(Box::new(re), 1, usize::MAX)
}

fn star(re: Re) -> Re {
    Re::Repeat(Box::new(re), 0, usize::MAX)
}

fn extension() -> Vec<Re> {
    vec![
        Re::Literal('.'),
        Re::Repeat(Box::new(Re::Class(|c| c.is_ascii_alphanumeric())), 1, 10),
    ]
}

static PROSE_PATH: LazyLock<Re> = LazyLock::new(|| {
    let posix_part = || {
        Re::Alt(vec![
            Re::Class(posix_char),
            Re::Seq(vec![
                Re::Literal('\\'),
                Re::Class(|c| matches!(c, '_' | '*' | '~' | '.' | '-')),
            ]),
        ])
    };
    let posix = Re::Seq(
        [
            vec![
                Re::NotBehind(|c| word(c) || matches!(c, '.' | '~' | '/' | '\\' | ':' | '@' | '-')),
                Re::Literal('/'),
                plus(Re::Seq(vec![plus(posix_part()), Re::Literal('/')])),
                star(posix_part()),
                Re::Class(|c| word(c) || matches!(c, '@' | '+' | '~' | '-')),
            ],
            extension(),
            vec![Re::NotAhead(|c| word(c) || c == '/' || c == '\\')],
        ]
        .concat(),
    );
    let windows = Re::Seq(
        [
            vec![
                Re::NotBehind(|c| word(c) || c == '\\' || c == '/'),
                Re::Class(|c| c.is_ascii_alphabetic()),
                Re::Literal(':'),
                Re::Literal('\\'),
                star(Re::Seq(vec![plus(Re::Class(win_part)), Re::Literal('\\')])),
                star(Re::Class(win_part)),
                Re::Class(|c| win_part(c) && c != '.'),
            ],
            extension(),
            vec![Re::NotAhead(|c| word(c) || c == '\\')],
        ]
        .concat(),
    );
    let unc = Re::Seq(
        [
            vec![
                Re::NotBehind(|c| word(c) || c == '\\'),
                Re::Literal('\\'),
                Re::Literal('\\'),
                plus(Re::Class(win_part)),
                plus(Re::Seq(vec![Re::Literal('\\'), plus(Re::Class(win_part))])),
            ],
            extension(),
            vec![Re::NotAhead(|c| word(c) || c == '\\')],
        ]
        .concat(),
    );
    Re::Alt(vec![posix, windows, unc])
});

/// A probe that reaches `MAX_PATH_CHARS` past `at` spends the whole budget, so the node yields nothing rather than a
/// shorter path than Node's.
fn prose_path_at(chars: &[char], at: usize, steps: &mut usize) -> Option<usize> {
    let input = Input {
        chars,
        limit: chars.len().min(at + MAX_PATH_CHARS),
    };
    let mut end = None;
    matches(&PROSE_PATH, &input, at, steps, &mut |reached, _| {
        end = Some(reached);
        true
    });
    end
}

struct Input<'a> {
    chars: &'a [char],
    limit: usize,
}

impl Input<'_> {
    fn at(&self, at: usize, steps: &mut usize) -> Option<char> {
        if at >= self.limit && self.limit < self.chars.len() {
            *steps = STEP_BUDGET + 1;
            return None;
        }
        self.chars.get(at).copied()
    }
}

/// Backtracking in JavaScript's order: alternatives left to right, repeats greedy. `next` gets the position reached and
/// answers whether the whole match succeeded.
fn matches(
    re: &Re,
    input: &Input,
    at: usize,
    steps: &mut usize,
    next: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    *steps += 1;
    if *steps > STEP_BUDGET {
        return false;
    }
    match re {
        Re::Class(test) => input.at(at, steps).is_some_and(test) && next(at + 1, steps),
        Re::Literal(want) => input.at(at, steps) == Some(*want) && next(at + 1, steps),
        Re::NotBehind(test) => !(at > 0 && test(input.chars[at - 1])) && next(at, steps),
        Re::NotAhead(test) => {
            let ahead = input.at(at, steps);
            *steps <= STEP_BUDGET && !ahead.is_some_and(test) && next(at, steps)
        }
        Re::Alt(choices) => choices
            .iter()
            .any(|choice| *steps <= STEP_BUDGET && matches(choice, input, at, steps, next)),
        Re::Seq(parts) => sequence(parts, input, at, steps, next),
        Re::Repeat(inner, min, max) => repeat(inner, *min, *max, 0, input, at, steps, next),
    }
}

fn sequence(
    parts: &[Re],
    input: &Input,
    at: usize,
    steps: &mut usize,
    next: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    match parts.split_first() {
        None => next(at, steps),
        Some((first, rest)) => matches(first, input, at, steps, &mut |reached, steps| {
            sequence(rest, input, reached, steps, next)
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn repeat(
    inner: &Re,
    min: usize,
    max: usize,
    count: usize,
    input: &Input,
    at: usize,
    steps: &mut usize,
    next: &mut dyn FnMut(usize, &mut usize) -> bool,
) -> bool {
    if count < max
        && matches(inner, input, at, steps, &mut |reached, steps| {
            reached > at && repeat(inner, min, max, count + 1, input, reached, steps, next)
        })
    {
        return true;
    }
    count >= min && *steps <= STEP_BUDGET && next(at, steps)
}
