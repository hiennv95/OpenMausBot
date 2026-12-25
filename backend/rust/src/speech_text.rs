//! Pinned Node's `server/tts/speech-text.ts`: a reply's Markdown read as speech (`speakable`), cut into the blocks a voice
//! speaks one at a time (`toUtterances`). Lengths are counted in UTF-16 code units, as JavaScript counts them.
//!
//! One difference is kept on purpose: Node cuts a long run of text with no spaces at the word boundaries `Intl.Segmenter`
//! finds. Here a run in a script written without spaces (Han, Hiragana, Katakana, Thai, Lao, Khmer, Myanmar) is cut at the
//! last character that fits, never before a combining mark; any other unspaced word stays whole, as Node keeps it.
use crate::js_data::{is_whitespace, trim};
use markdown::mdast::Node;
use markdown::{ParseOptions, to_mdast};
use regex::{Captures, Regex};
use std::sync::LazyLock;

/// The first spoken block bounds time to first audio, so the voice path caps it tighter than the general maximum.
pub const VOICE_FIRST_BLOCK_MAX_CHARS: usize = 90;

/// JavaScript's `\s`.
const WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
/// JavaScript's `.`: anything but a line terminator.
const DOT: &str = r"[^\n\r\x{2028}\x{2029}]";

fn pattern(text: &str) -> Regex {
    Regex::new(&text.replace("WS", WS).replace("DOT", DOT)).expect("speech pattern")
}

macro_rules! patterns {
    ($($name:ident = $text:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| pattern($text));)*
    };
}

patterns! {
    BACKTICK_FENCE = r"```([^\n]*)\n(?s:.)*?(?:```|\z)";
    TILDE_FENCE = r"~~~([^\n]*)\n(?s:.)*?(?:~~~|\z)";
    IMAGE = r"!\[([^\]]*)\]\([^)]*\)";
    LINK = r"\[([^\]]+)\]\([^)]*\)";
    ANGLE_LINK = r"<https?://[^>WS]+>";
    BARE_LINK = r"(?-u:\b)https?://[^WS]+";
    TABLE_RULE = r"(?m)^[WS]*\|?[WS:\-]*\|[WS|:\-]*$";
    TABLE_ROW = r"(?m)^[WS]*\|(DOT+)\|[WS]*$";
    INLINE_CODE = r"`([^`\n]+)`";
    HEADING = r"(?m)^[WS]{0,3}#{1,6}[WS]+(DOT*)$";
    ENDS_SENTENCE = r"[.!?:;][WS]*\z";
    BULLET = r"(?m)^[WS]*[\-*+][WS]+";
    NUMBERED = r"(?m)^[WS]*[0-9]+[.)][WS]+";
    QUOTE = r"(?m)^[WS]*>[WS]?";
    RULE = r"(?m)^[WS]*(?:[\-*_][WS]*){3,}$";
    STRIKE = r"~~(DOT*?)~~";
    CHECKBOX = r"\[[ xX]\][WS]*";
    PATH = r"(?:[A-Za-z0-9_.@\-]+/){1,}([A-Za-z0-9_.\-]+\.[A-Za-z0-9_]{1,6})(?-u:\b)";
    EMOJI = r"[\x{1F000}-\x{1FAFF}\x{2600}-\x{27BF}\x{FE00}-\x{FE0F}\x{2190}-\x{21FF}\x{2B00}-\x{2BFF}]";
    BLANK_LINES = r"\n{2,}";
    NEWLINE = r"\n";
    SPACES = r"[WS]+";
    SPACE_BEFORE_MARK = r"[WS]+([.,!?;:])";
    STOPS = r"(?:\.[WS]*){2,}";
    COMMA_STOP = r",[WS]*\.";
    SPOKEN = r"[\p{L}\p{N}]";
    UNSPACED = r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Thai}\p{Lao}\p{Khmer}\p{Myanmar}]";
    MARK = r"\p{M}";
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Every `emphasis` and `strong` marker of the Markdown, as `fromMarkdown` positions them, cut out of the text.
fn strip_emphasis(text: &str) -> String {
    let Ok(root) = to_mdast(text, &ParseOptions::default()) else {
        return text.to_owned();
    };
    let mut pending = vec![&root];
    let mut markers: Vec<(usize, usize)> = Vec::new();
    while let Some(node) = pending.pop() {
        if let Some(children) = node.children() {
            pending.extend(children.iter());
        }
        let width = match node {
            Node::Strong(_) => 2,
            Node::Emphasis(_) => 1,
            _ => continue,
        };
        let Some(position) = node.position() else {
            continue;
        };
        let (start, end) = (position.start.offset, position.end.offset);
        markers.push((start, start + width));
        markers.push((end.saturating_sub(width), end));
    }
    markers.sort_by_key(|marker| marker.0);
    let mut out = String::new();
    let mut cursor = 0;
    for (start, end) in markers {
        // `slice` with an end before its start is empty.
        if let Some(part) = text.get(cursor..start) {
            out.push_str(part);
        }
        cursor = end;
    }
    out.push_str(text.get(cursor..).unwrap_or(""));
    out
}

fn describe_code_block(fence: &str) -> String {
    let lang: String = trim(fence)
        .split(is_whitespace)
        .next()
        .unwrap_or("")
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || *character == '+' || *character == '#'
        })
        .collect::<String>()
        .to_ascii_lowercase();
    let name = match lang.as_str() {
        "ts" | "tsx" => "TypeScript",
        "js" | "jsx" => "JavaScript",
        "py" => "Python",
        "sh" | "bash" | "zsh" => "shell",
        "json" => "JSON",
        "yml" | "yaml" => "YAML",
        "sql" => "SQL",
        "rs" => "Rust",
        "go" => "Go",
        "swift" => "Swift",
        "diff" => "diff",
        _ => return ". (a code block) ".to_owned(),
    };
    format!(". (a {name} code block) ")
}

fn replace(text: &str, pattern: &Regex, with: impl regex::Replacer) -> String {
    pattern.replace_all(text, with).into_owned()
}

/// Pinned Node's `speakable`.
pub fn speakable(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    // Fenced code first: nothing inside it may meet the rules below.
    let mut text = replace(input, &BACKTICK_FENCE, |found: &Captures| {
        describe_code_block(&found[1])
    });
    text = replace(&text, &TILDE_FENCE, |found: &Captures| {
        describe_code_block(&found[1])
    });
    text = strip_emphasis(&text);
    // Images before links: the syntax differs by one character.
    text = replace(&text, &IMAGE, |found: &Captures| {
        let description = strip_emphasis(&found[1]);
        if description.is_empty() {
            ". (an image) ".to_owned()
        } else {
            format!(". (image: {description}) ")
        }
    });
    text = replace(&text, &LINK, "${1}");
    text = replace(&text, &ANGLE_LINK, " a link ");
    text = replace(&text, &BARE_LINK, " a link ");
    text = replace(&text, &TABLE_RULE, "");
    text = replace(&text, &TABLE_ROW, |found: &Captures| {
        found[1]
            .split('|')
            .map(trim)
            .filter(|cell| !cell.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    });
    text = replace(&text, &INLINE_CODE, |found: &Captures| {
        let code = &found[1];
        if units(code) <= 40 {
            code.to_owned()
        } else {
            " that snippet ".to_owned()
        }
    });
    text = replace(&text, &HEADING, |found: &Captures| {
        let head = &found[1];
        if ENDS_SENTENCE.is_match(head) {
            head.to_owned()
        } else {
            format!("{}.", trim(head))
        }
    });
    text = replace(&text, &BULLET, "");
    text = replace(&text, &NUMBERED, "");
    text = replace(&text, &QUOTE, "");
    text = replace(&text, &RULE, "");
    text = replace(&text, &STRIKE, "${1}");
    text = replace(&text, &CHECKBOX, "");
    text = replace(&text, &PATH, "${1}");
    // A voice either ignores emoji or announces them by name.
    text = replace(&text, &EMOJI, "");
    text = replace(&text, &BLANK_LINES, ". ");
    text = replace(&text, &NEWLINE, ". ");
    text = replace(&text, &SPACES, " ");
    text = replace(&text, &SPACE_BEFORE_MARK, "${1}");
    text = replace(&text, &STOPS, ". ");
    text = replace(&text, &COMMA_STOP, ".");
    let text = trim(&text);
    // A synthesizer renders a lone full stop as a click: nothing to say means nothing to send.
    if SPOKEN.is_match(text) {
        text.to_owned()
    } else {
        String::new()
    }
}

const ABBREVIATIONS: [&str; 10] = [
    "e.g", "i.e", "etc", "vs", "Dr", "Mr", "Mrs", "Ms", "No", "approx",
];

fn ascii_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// The lookbehinds of Node's `BOUNDARY`: not after a full stop or digit, nor after a word that only abbreviates.
fn held_back(text: &str, at: usize) -> bool {
    let before = &text[..at];
    if before
        .chars()
        .next_back()
        .is_some_and(|previous| previous == '.' || previous.is_ascii_digit())
    {
        return true;
    }
    ABBREVIATIONS.iter().any(|word| {
        before
            .strip_suffix(word)
            .is_some_and(|rest| !rest.chars().next_back().is_some_and(ascii_word))
    })
}

/// Node's `text.replace(BOUNDARY, "$1$2\u0000")`: a sentence's end and its closing quotes, then a cut in place of the
/// spaces after them.
fn mark_sentences(text: &str) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let byte = |index: usize| chars.get(index).map_or(text.len(), |(at, _)| *at);
    let mut out = String::new();
    let mut copied = 0;
    let mut index = 0;
    while index < chars.len() {
        let (at, character) = chars[index];
        if matches!(character, '.' | '!' | '?') && !held_back(text, at) {
            let mut next = index + 1;
            while next < chars.len() && matches!(chars[next].1, '"' | '\'' | ')' | ']') {
                next += 1;
            }
            let closed = next;
            while next < chars.len() && is_whitespace(chars[next].1) {
                next += 1;
            }
            if next > closed {
                out.push_str(&text[copied..byte(closed)]);
                out.push('\0');
                copied = byte(next);
                index = next;
                continue;
            }
        }
        index += 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn last_index_of(haystack: &[u16], needle: &str) -> Option<usize> {
    let needle: Vec<u16> = needle.encode_utf16().collect();
    (0..=haystack.len().checked_sub(needle.len())?)
        .rev()
        .find(|&at| haystack[at..at + needle.len()] == needle[..])
}

/// The cut Node's `unspacedCut` finds, for the scripts written without spaces; none (`0`) for any other word.
fn unspaced_cut(text: &[u16], most: usize) -> usize {
    let decoded = String::from_utf16_lossy(&text[..most.min(text.len())]);
    if !UNSPACED.is_match(&decoded) {
        return 0;
    }
    let whole = String::from_utf16_lossy(text);
    let mut cut = 0;
    let mut used = 0;
    let mut characters = whole.chars().peekable();
    while let Some(character) = characters.next() {
        used += character.len_utf16();
        if used > most {
            break;
        }
        let next_is_mark = characters
            .peek()
            .is_some_and(|next| MARK.is_match(next.encode_utf8(&mut [0; 4])));
        if !next_is_mark {
            cut = used;
        }
    }
    cut
}

fn js_trimmed(units: &[u16]) -> String {
    trim(&String::from_utf16_lossy(units)).to_owned()
}

/// Pinned Node's `splitLong`.
fn split_long(text: &str, most: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest: Vec<u16> = text.encode_utf16().collect();
    while rest.len() > most {
        let window = &rest[..most];
        let clause = [", ", "; ", " — "]
            .iter()
            .filter_map(|mark| last_index_of(window, mark))
            .max();
        let mut cut = match clause {
            Some(at) if 2 * at > most => at + 1,
            _ => last_index_of(window, " ").unwrap_or(0),
        };
        if cut == 0 {
            cut = unspaced_cut(&rest, most);
        }
        if cut == 0 {
            break;
        }
        out.push(js_trimmed(&rest[..cut]));
        rest = js_trimmed(&rest[cut..]).encode_utf16().collect();
    }
    if !rest.is_empty() {
        out.push(String::from_utf16_lossy(&rest));
    }
    out
}

/// Pinned Node's `toUtterances(input, { minChars, maxChars, firstBlockMaxChars })`.
pub fn to_utterances(
    input: &str,
    min_chars: usize,
    max_chars: usize,
    first_block_max_chars: Option<usize>,
) -> Vec<String> {
    let text = speakable(input);
    if text.is_empty() {
        return Vec::new();
    }
    let marked = mark_sentences(&text);
    let mut out: Vec<String> = Vec::new();
    for piece in marked
        .split('\0')
        .map(trim)
        .filter(|piece| !piece.is_empty())
    {
        let parts = if units(piece) <= max_chars {
            vec![piece.to_owned()]
        } else {
            split_long(piece, max_chars)
        };
        for part in parts {
            match out.last_mut() {
                Some(previous)
                    if units(previous) + units(&part) < max_chars
                        && (units(previous) < min_chars || units(&part) < min_chars) =>
                {
                    previous.push(' ');
                    previous.push_str(&part);
                }
                _ => out.push(part),
            }
        }
    }
    // The cap goes on the assembled first block: the merge above can glue a later piece onto it.
    if let (Some(most), Some(first)) = (first_block_max_chars, out.first())
        && units(first) > most
    {
        let first = out.remove(0);
        for (at, part) in split_long(&first, most).into_iter().enumerate() {
            out.insert(at, part);
        }
    }
    out
}

/// `toUtterances(text, { firstBlockMaxChars: VOICE_FIRST_BLOCK_MAX_CHARS })`, as the voice routes call it.
pub fn voice_utterances(input: &str) -> Vec<String> {
    to_utterances(input, 12, 320, Some(VOICE_FIRST_BLOCK_MAX_CHARS))
}

#[cfg(test)]
mod tests;
