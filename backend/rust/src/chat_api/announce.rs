//! Whether a reply only announced the next step. Pinned Node: `chat-announcement.ts` and `blankCode`.
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

macro_rules! re {
    ($pattern:expr) => {{
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("pattern"));
        &*PATTERN
    }};
}

const VERBS: &str =
    "execute|send|type|press|launch|open|check|inspect|read|fetch|run|create|write|verify";

/// Fenced blocks, indented blocks and inline code replaced by NULs, lines kept.
fn blank_code(text: &str) -> String {
    let hide = |line: &str| "\0".repeat(line.chars().count());
    let mut fence = String::new();
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let found = re!(r"^ {0,3}(`{3,}|~{3,})([^\r]*)").captures(line);
            let (run, rest) = found.as_ref().map_or(("", ""), |m| {
                (
                    m.get(1).map_or("", |m| m.as_str()),
                    m.get(2).map_or("", |m| m.as_str()),
                )
            });
            if !fence.is_empty() {
                if run.chars().next() == fence.chars().next()
                    && run.len() >= fence.len()
                    && rest.trim().is_empty()
                {
                    fence.clear();
                }
                return hide(line);
            }
            if run.is_empty() || (run.starts_with('`') && rest.contains('`')) {
                return if line.starts_with("    ") || line.starts_with('\t') {
                    hide(line)
                } else {
                    line.to_owned()
                };
            }
            fence = run.to_owned();
            hide(line)
        })
        .collect();
    hide_inline(&lines.join("\n"))
}

/// A backtick run closes at the next run of its own length in the same paragraph.
fn hide_inline(text: &str) -> String {
    let tokens: Vec<regex::Match> = re!(r"`+|\n[ \t]*\n").find_iter(text).collect();
    let mut closers = HashMap::new();
    let mut next_of_length = HashMap::new();
    for (index, token) in tokens.iter().enumerate().rev() {
        if !token.as_str().starts_with('`') {
            next_of_length.clear();
            continue;
        }
        if let Some(closer) = next_of_length.get(&token.len()) {
            closers.insert(index, *closer);
        }
        next_of_length.insert(token.len(), index);
    }
    let mut out = String::new();
    let (mut at, mut index) = (0, 0);
    while index < tokens.len() {
        if let Some(&closer) = closers.get(&index) {
            let (start, end) = (tokens[index].start(), tokens[closer].end());
            out.push_str(&text[at..start]);
            out.extend(
                text[start..end]
                    .chars()
                    .map(|c| if c == '\n' { '\n' } else { '\0' }),
            );
            at = end;
            index = closer;
        }
        index += 1;
    }
    out.push_str(&text[at..]);
    out
}

fn quoted(text: &str) -> String {
    re!(r#"“[^”]*”|「[^」]*」|『[^』]*』|"[^"]*""#)
        .replace_all(text, "…")
        .into_owned()
}

fn last_paragraph(text: &str) -> &str {
    re!(r"\n\s*\n")
        .split(text.trim())
        .last()
        .unwrap_or_default()
        .trim()
}

fn chinese(prose: &str) -> bool {
    let paragraph = last_paragraph(prose);
    if paragraph.encode_utf16().count() > 400 || re!(r"(?m)^\s*>").is_match(paragraph) {
        return false;
    }
    let unquoted = quoted(&re!(r"\s*\n\s*").replace_all(paragraph, ""));
    let tail = unquoted
        .trim_end_matches(['。', '！'])
        .rsplit(['。', '！'])
        .next()
        .unwrap_or_default()
        .trim();
    let Some(opening) = re!(r"^(?:(?:好的|收到)[，,。]\s*)?(?:(?:接下[来來]|下一步)[，,]?\s*)?(?:我(?:[会會将將]|先|去|[现現]在|[马馬]上|立刻|切(?:[换換])?到[^，,。！？\n]{1,40}[，,]\s*先)|[让讓]我)(?:[会會将將]|先|立即|直接|就|去|[来來]|[开開]始){0,3}\s*").find(tail) else {
        return false;
    };
    let action = re!(r"^按[^，,。！？\n]{1,80}[，,]\s*").replace(&tail[opening.end()..], "");
    if re!(r"^[确確][认認]\s*[:：].*(?:已|完毕|完畢|无需|無需)").is_match(&action) {
        return false;
    }
    re!(r"^(?:在[^。！？?，、\n]{1,40}?(?:里|裡|中|上))?(?:打[开開]|開啟|[读讀]取|查[询詢看找]|看看|[确確][认認]|[检檢]查|[执執]行|[运運]行|[创創]建|生成|整理|保存|[写寫]入|搜[索尋]|[获獲]取|[调調]用|[处處]理|核[对對实實]|[制製]作|建立|更新|拉取|同步|导出|匯出|汇总|彙總|[发發]送|把[^。！？?\n]{1,160}?(?:放[到进進入]|做成|整理|清[点點]|保存|[写寫]入|[制製]作|生成|汇总|彙總))")
        .find(&action)
        .is_some_and(|found| !action[found.end()..].starts_with(['了', '过', '過', '完']))
}

fn announcing_sentence(reply: &str) -> bool {
    let blanked = blank_code(reply);
    let trimmed = blanked.trim();
    // Sentences end at `.` or `!` followed by white space.
    let mut last = 0;
    for found in re!(r"[.!]\s+").find_iter(trimmed) {
        last = found.end();
    }
    if last == 0 {
        return false;
    }
    let sentence = trimmed[last..].trim_start_matches(['*', '_']);
    static ANNOUNCES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)^(?:now,?\s+)?(?:let me|i['\x{{2019}}]ll|i will|i(?:['\x{{2019}}]m| am) going to)\s+(?:now\s+)?(?:{VERBS}|pull|look|search|navigate|load)(?-u:\b)"
        ))
        .expect("pattern")
    });
    ANNOUNCES.is_match(sentence)
        && !re!(r"(?i)(?-u:\b)(?:after|once|when|if|until|before)\s+you(?-u:\b)|(?-u:\b)wait(?:ing)?\s+for\s+you(?-u:\b)")
            .is_match(sentence)
}

pub(super) fn announces_action(text: &str) -> bool {
    let reply = text.trim().replace('’', "'");
    let length = reply.encode_utf16().count();
    if reply.is_empty() || length > 4_000 || reply.contains('?') {
        return false;
    }
    if re!(r"[？\p{Script=Han}]").is_match(&reply) {
        let prose = blank_code(text);
        if prose.contains('？')
            || re!(r"(?:确认|確認|授权|授權|批准|同意|许可|許可)之?[后後]|(?:等(?:待)?|待)[你您]|(?:需要|请|請|须|須)[你您]先?(?:确认|確認|授权|授權|批准|同意)")
                .is_match(&quoted(&prose))
        {
            return false;
        }
        if chinese(&prose) {
            return true;
        }
    }
    if length > 400 {
        let tail = last_paragraph(&reply);
        static LONG: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
                r"(?i)^(?:let me|i['\x{{2019}}]ll|i will|i(?:['\x{{2019}}]m| am) going to)\s+(?:now\s+)?(?:{VERBS})(?-u:\b)"
            ))
            .expect("pattern")
        });
        return tail.encode_utf16().count() <= 400 && LONG.is_match(tail);
    }
    let know = re!(r"(?i)^let me know(?-u:\b)").is_match(&reply);
    re!(r"(?:[:\x{2014}\x{2013}]|\.\.\.|\x{2026})$").is_match(&reply)
        || announcing_sentence(&reply)
        || (!know && re!(r"(?i)^(?:checking|let me|i'll|i will|i'm going to|i am going to|opening|pulling|looking|searching|navigating|reading|fetching|loading|now (?:i'll|let me|opening|checking|pulling|reading))(?-u:\b)").is_match(&reply))
        || re!(r"(?i)^i(?:['\x{2019}]m| am)(?-u:\b)[^.!?\n]*(?-u:\b)and (?:i )?will\s+(?:launch|open|check|pull|look|search|navigate|read|fetch|load|run|inspect)(?-u:\b)").is_match(&reply)
}
