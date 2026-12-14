use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}_-]+").expect("word pattern"));
static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@[\p{L}\p{N}._-]+").expect("mention pattern"));
static INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`[^`\n]*`").expect("code pattern"));
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[\"“”][^\"“”\n]*[\"“”]").expect("quote pattern"));
static FENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(`{3,}|~{3,})").expect("fence pattern"));
static CONTINUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}_]").expect("continuation pattern"));
static DOTTED_CONTINUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[.+-][\p{L}\p{M}\p{N}_]").expect("continuation pattern"));

const STOP_COMMANDS: &[&str] = &[
    "stop",
    "halt",
    "cancel",
    "abort",
    "stopp",
    "stoppen",
    "detener",
    "arrêter",
    "रोकें",
    "interrompi",
    "ferma",
    "停止",
    "중지",
    "멈추기",
    "zatrzymaj",
    "parar",
    "стоп",
    "остановить",
    "durdur",
    "зупинити",
    "dừng",
];

const STOP_FILLERS: &[&str] = &[
    "now",
    "please",
    "right",
    "immediately",
    "asap",
    "it",
    "that",
    "this",
    "everything",
    "all",
    "alles",
    "bitte",
    "sofort",
    "jetzt",
    "todo",
    "ahora",
    "tout",
    "maintenant",
    "tutto",
    "ora",
    "subito",
    "tudo",
    "agora",
    "wszystko",
    "teraz",
    "всё",
    "все",
    "сейчас",
    "пожалуйста",
    "зараз",
    "hepsini",
    "şimdi",
    "lütfen",
];

fn mentions_only(span: &str) -> String {
    let kept: Vec<&str> = MENTION
        .find_iter(span)
        .map(|found| found.as_str())
        .collect();
    if kept.is_empty() {
        "quoted".to_owned()
    } else {
        kept.join(" ")
    }
}

fn mask_quoted_and_code(value: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut fence = String::new();
    for line in value.split('\n') {
        if !fence.is_empty() {
            let closing = line.trim().starts_with(fence.as_str());
            kept.push(if closing {
                String::new()
            } else {
                mentions_only(line)
            });
            if closing {
                fence.clear();
            }
            continue;
        }
        if let Some(opened) = FENCE.captures(line) {
            fence = opened[1].to_owned();
            continue;
        }
        if line.trim_start().starts_with('>') {
            kept.push(mentions_only(line));
            continue;
        }
        let without_code =
            INLINE_CODE.replace_all(line, |caps: &regex::Captures<'_>| mentions_only(&caps[0]));
        kept.push(
            QUOTED
                .replace_all(&without_code, |caps: &regex::Captures<'_>| {
                    mentions_only(&caps[0])
                })
                .into_owned(),
        );
    }
    kept.join("\n")
}

pub(crate) fn is_mention_boundary(line: &str, at: usize) -> bool {
    if at == 0 {
        return true;
    }
    let Some(before) = line[..at].chars().next_back() else {
        return true;
    };
    (before.is_whitespace() && before != '\u{85}')
        || before == '\u{FEFF}'
        || matches!(
            before,
            '(' | '*'
                | '_'
                | '~'
                | '['
                | '{'
                | '<'
                | '\''
                | '"'
                | '\u{2018}'
                | '\u{201C}'
                | '\u{3008}'
                | '\u{300A}'
                | '\u{300C}'
                | '\u{300E}'
                | '\u{3010}'
                | '\u{FF08}'
        )
}

pub(crate) fn is_mention_continuation(text: &str) -> bool {
    CONTINUATION.is_match(text)
}

pub(crate) fn is_stop_command(text: &str) -> bool {
    let masked = mask_quoted_and_code(text);
    let line: String = masked.nfc().collect::<String>().to_lowercase();
    let mut names = ["everyone", "all"];
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut search = 0;
    while let Some(found) = line[search..].find('@') {
        let at = search + found;
        if !is_mention_boundary(&line, at) {
            return false;
        }
        let name = names.iter().find(|candidate| {
            let Some(tail) = line[at + 1..].strip_prefix(**candidate) else {
                return false;
            };
            !is_mention_continuation(tail) && !DOTTED_CONTINUATION.is_match(tail)
        });
        let Some(name) = name else {
            return false;
        };
        parts.push(&line[start..at]);
        start = at + 1 + name.len();
        search = start;
    }
    parts.push(&line[start..]);
    let joined = parts.join(" ");
    let words: Vec<&str> = WORD
        .find_iter(&joined)
        .map(|found| found.as_str())
        .collect();
    words.iter().any(|word| STOP_COMMANDS.contains(word))
        && words
            .iter()
            .all(|word| STOP_COMMANDS.contains(word) || STOP_FILLERS.contains(word))
}

#[cfg(test)]
mod tests {
    use super::is_stop_command;

    #[test]
    fn plain_stop_words_match_the_node_oracle() {
        for text in [
            "stop",
            "Stop now!",
            "please stop",
            "STOP STOP",
            "cancel that",
            "abort",
            "halt it",
            "stop everything",
        ] {
            assert!(is_stop_command(text), "{text}");
        }
    }

    #[test]
    fn localized_stop_words_match_the_node_oracle() {
        for text in [
            "stopp",
            "alles stoppen",
            "Bitte stoppen!",
            "STOPP",
            "detener",
            "detener todo",
            "arrêter",
            "arrêter tout",
            "रोकें",
            "interrompi",
            "ferma tutto",
            "停止",
            "중지",
            "멈추기",
            "zatrzymaj",
            "zatrzymaj wszystko",
            "parar",
            "parar agora",
            "стоп",
            "остановить всё",
            "durdur",
            "lütfen durdur",
            "зупинити",
            "dừng",
            "D\u{1EEB}ng",
            "Du\u{31B}\u{300}ng",
        ] {
            assert!(is_stop_command(text), "{text}");
        }
    }

    #[test]
    fn sentences_with_a_stop_word_are_not_stops() {
        for text in [
            "stoppen wir das Projekt?",
            "bitte nicht stoppen",
            "Stopp-Schild bestellen",
            "wann soll ich stoppen",
            "no detener",
            "detener el servidor",
            "arrêter de fumer",
            "ne pas arrêter",
            "रोकें नहीं",
            "non interrompi",
            "ferma il server",
            "停止服务",
            "不要停止",
            "停止してください",
            "중지 말고 계속",
            "nie zatrzymaj",
            "parar de compartilhar",
            "não parar",
            "не остановить",
            "стоп-лосс на 5%",
            "durdur ve yeniden başlat",
            "не зупинити",
            "dừng lại sau khi xong",
            "alles",
            "bitte",
            "todo",
            "`stopp`",
            "\"alles stoppen\"",
            "> alles stoppen",
        ] {
            assert!(!is_stop_command(text), "{text}");
        }
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[(self.next() % items.len() as u64) as usize]
        }
    }

    #[test]
    fn properties_hold_over_generated_lines() {
        const TRUE_WORDS: &[&str] = &["stop", "halt", "please", "now", "alles", "stoppen", "bitte"];
        const OTHER_WORDS: &[&str] = &["banana", "server", "project", "continue", "tomorrow"];
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..500 {
            let count = 1 + (rng.next() & 3) as usize;
            let words: Vec<&str> = (0..count)
                .map(|_| {
                    if rng.next().is_multiple_of(3) {
                        rng.pick(OTHER_WORDS)
                    } else {
                        rng.pick(TRUE_WORDS)
                    }
                })
                .collect();
            let line = words.join(" ");
            let expected = words
                .iter()
                .all(|word| TRUE_WORDS.contains(word) || word == &"stoppen")
                && words
                    .iter()
                    .any(|word| ["stop", "halt", "stoppen"].contains(word))
                && !words.iter().any(|word| OTHER_WORDS.contains(word));
            assert_eq!(is_stop_command(&line), expected, "{line}");
            assert_eq!(
                is_stop_command(&line.to_ascii_uppercase()),
                is_stop_command(&line),
                "case invariance: {line}"
            );
            assert_eq!(
                is_stop_command(&format!("@everyone {line}")),
                is_stop_command(&line),
                "everyone prefix: {line}"
            );
            if is_stop_command(&line) {
                assert!(
                    !is_stop_command(&format!("{line} banana")),
                    "appended word must break stop: {line}"
                );
            }
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_and_stay_deterministic() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        for _ in 0..300 {
            let len = (rng.next() % 96) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| (rng.next() % 256) as u8).collect();
            let text = String::from_utf8_lossy(&bytes);
            let first = is_stop_command(&text);
            assert_eq!(first, is_stop_command(&text));
            assert_eq!(first, is_stop_command(&text.to_uppercase()));
        }
    }

    #[test]
    fn masked_stop_words_never_stop() {
        for word in ["stop", "halt", "stoppen", "arrêter", "dừng"] {
            assert!(!is_stop_command(&format!("\"{word}\"")), "quoted {word}");
            assert!(!is_stop_command(&format!("`{word}`")), "code {word}");
            assert!(!is_stop_command(&format!("> {word}")), "quoted line {word}");
            assert!(
                !is_stop_command(&format!("```\n{word}\n```")),
                "fenced {word}"
            );
        }
    }

    #[test]
    fn everyone_tags_match_and_other_tags_do_not() {
        assert!(is_stop_command("@everyone stop"));
        assert!(is_stop_command("@everyone alles stoppen"));
        assert!(!is_stop_command("@everyone-else stop"));
        assert!(!is_stop_command("@Ben stop"));
        assert!(!is_stop_command("stop @Todo"));
        assert!(!is_stop_command("/@everyone stop"));
        assert!(!is_stop_command("@everyone stop @Todo"));
        assert!(!is_stop_command("@everyoneplease stop"));
    }
}
