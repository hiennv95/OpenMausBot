//! What a run's last reply says to the person, and the notification it causes (pinned Node server/automation-reports.ts
//! `readRunReply`, server/notify.ts `buildNotification`, server/message-db.ts `logNotification`).
use super::Turns;
use omb_backend::workspace_lease::WorkspaceLease;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::LazyLock;

const LOG_LIMIT: i64 = 500;
const BODY_MAX: usize = 140;
const NOTHING_TO_ASK: [&str; 27] = [
    "none",
    "nothing",
    "n/a",
    "nil",
    "-",
    "—",
    "无",
    "無",
    "没有",
    "沒有",
    "无需",
    "暂无",
    "なし",
    "없음",
    "нет",
    "ninguna",
    "ninguno",
    "nada",
    "aucune",
    "aucun",
    "rien",
    "keine",
    "nichts",
    "nenhuma",
    "nenhum",
    "không",
    "ไม่มี",
];

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("fixed pattern")
}

static QUIET: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?i)^[\s*_`"'.!-]*nothing new[\s*_`"'.!-]*$"#));
static QUIET_JSON: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^[\s`]*\{\s*"quiet"\s*:\s*true\s*\}[\s`]*$"#));
static FENCE: LazyLock<Regex> = LazyLock::new(|| pattern(r"```[\s\S]*?```"));

#[derive(Debug, PartialEq)]
pub(super) enum Reply {
    Quiet,
    Said {
        text: String,
        question: Option<String>,
    },
}

fn starts_needs_input(line: &str) -> bool {
    line.get(..12)
        .is_some_and(|head| head.eq_ignore_ascii_case("needs input:"))
}

/// The question a reply ends on: its last line starts with `NEEDS INPUT:`, or the line before a closing `Default:` line.
fn question_of(lines: &[&str]) -> Option<(usize, String)> {
    let filled = |to: usize| lines[..to].iter().rposition(|line| !line.trim().is_empty());
    let last = filled(lines.len())?;
    let closing = lines[last].trim();
    let at = if closing
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case("default:"))
    {
        filled(last)?
    } else {
        last
    };
    let line = lines[at].trim();
    if !starts_needs_input(line) {
        return None;
    }
    let value = line[12..].trim();
    let bare = value
        .trim_end_matches(['.', '!', '。', '！'])
        .to_lowercase();
    if NOTHING_TO_ASK.contains(&bare.as_str()) {
        return None;
    }
    let mut asked = vec![value];
    asked.extend(&lines[at + 1..]);
    let question = asked.join("\n").trim().to_owned();
    (!question.is_empty()).then_some((at, question))
}

pub(super) fn read_reply(text: &str) -> Reply {
    let lines: Vec<&str> = text
        .trim()
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let last = lines.last().copied().unwrap_or("");
    if text.trim().is_empty() || QUIET.is_match(last) || QUIET_JSON.is_match(last) {
        return Reply::Quiet;
    }
    let Some((at, question)) = question_of(&lines) else {
        return Reply::Said {
            text: text.trim().to_owned(),
            question: None,
        };
    };
    let mut kept = lines.clone();
    kept[at] = lines[at].trim_start()[12..].trim_start();
    Reply::Said {
        text: kept.join("\n").trim().to_owned(),
        question: Some(question),
    }
}

/// `summarize` without its Markdown reading: fenced code is left out and the rest made one line. Other marks stay.
fn summarize(text: &str) -> String {
    let line = FENCE
        .replace_all(text, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.encode_utf16().count() <= BODY_MAX {
        return line;
    }
    let mut kept = String::new();
    let mut units = 0;
    for character in line.chars() {
        units += character.len_utf16();
        if units > BODY_MAX - 1 {
            break;
        }
        kept.push(character);
    }
    format!("{}…", kept.trim_end())
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Done,
    Question,
    RoutineFailed,
}

/// `buildNotification`, in English: none for a bot whose notifications are off, or a "done" with nothing to say.
fn build(
    kind: Kind,
    bot: &Value,
    thread: &str,
    detail: &str,
    (scheduled, push_line): (bool, Option<&str>),
) -> Option<Map<String, Value>> {
    if bot["notifications"] == false {
        return None;
    }
    let body = summarize(detail);
    if matches!(kind, Kind::Done) && body.is_empty() {
        return None;
    }
    let name = bot["name"].as_str().unwrap_or("");
    let (slug, title) = match kind {
        Kind::Done => ("done", format!("{name} finished")),
        Kind::Question => ("question", format!("{name} has a question")),
        Kind::RoutineFailed => ("routine-failed", format!("{name}'s routine failed")),
    };
    let mut entry = Map::new();
    entry.insert("kind".into(), slug.into());
    entry.insert("botId".into(), bot["id"].clone());
    entry.insert("botName".into(), name.into());
    entry.insert("threadId".into(), thread.into());
    entry.insert("title".into(), title.into());
    entry.insert("body".into(), body.into());
    if let Some(avatar) = bot["avatarUrl"].as_str().filter(|url| !url.is_empty()) {
        entry.insert("avatarUrl".into(), avatar.into());
    }
    if matches!(kind, Kind::Done) {
        if scheduled {
            entry.insert("routine".into(), true.into());
        }
        if let Some(line) = push_line.filter(|line| !line.is_empty()) {
            entry.insert("pushLine".into(), line.into());
        }
    }
    Some(entry)
}

/// The notification goes into the feed's log and to who watches. A write that fails still sends it.
pub(super) fn send(
    turns: &Turns,
    lease: &WorkspaceLease,
    kind: Kind,
    bot: &Value,
    thread: &str,
    detail: &str,
    routine: (bool, Option<&str>),
) {
    let Some(mut entry) = build(kind, bot, thread, detail, routine) else {
        return;
    };
    let at = crate::workspace::now_ms().unwrap_or(0);
    entry.insert("id".into(), uuid::Uuid::new_v4().to_string().into());
    entry.insert("at".into(), at.into());
    entry.insert("read".into(), false.into());
    let written = turns.writes.writable.messages.write(lease, |tx| {
        let column = |key: &str| entry.get(key).and_then(Value::as_str);
        tx.execute(
            "INSERT INTO notification_log(id, at, kind, bot_id, bot_name, thread_id, group_id, title, body, avatar_url, for_person, read) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, NULL, 0)",
            rusqlite::params![
                column("id"), at, column("kind"), column("botId"), column("botName"), column("threadId"),
                column("title"), column("body"), column("avatarUrl"),
            ],
        )
        .and_then(|_| {
            tx.execute(
                "DELETE FROM notification_log WHERE id NOT IN (SELECT id FROM notification_log ORDER BY at DESC, rowid DESC LIMIT ?1)",
                [LOG_LIMIT],
            )
        })
        .map_err(io::Error::other)
    });
    if let Err(cause) = written {
        eprintln!("notify: the notification was not saved to the feed: {cause}");
    }
    let workspace = &turns.writes.app.workspace;
    let mut state = workspace.state.lock().expect("workspace lock");
    workspace.publish_frame(&mut state, "notify", json!({ "notification": entry }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_quiet_a_question_or_words() {
        for quiet in [
            "",
            "NOTHING NEW",
            "All checked.\n**Nothing new.**",
            "{ \"quiet\": true }",
        ] {
            assert_eq!(read_reply(quiet), Reply::Quiet, "{quiet}");
        }
        assert_eq!(
            read_reply("Two left.\nNEEDS INPUT: which one?\nDefault: the first"),
            Reply::Said {
                text: "Two left.\nwhich one?\nDefault: the first".into(),
                question: Some("which one?\nDefault: the first".into()),
            }
        );
        assert_eq!(
            read_reply("Done.\nneeds input: none."),
            Reply::Said {
                text: "Done.\nneeds input: none.".into(),
                question: None,
            }
        );
    }

    #[test]
    fn a_notification_follows_the_bots_setting_and_is_one_short_line() {
        let bot = json!({"id": "b", "name": "Walk", "notifications": false});
        assert!(build(Kind::Done, &bot, "t", "Daily: ok", (false, None)).is_none());
        let bot = json!({"id": "b", "name": "Walk"});
        assert!(build(Kind::Done, &bot, "t", "```\ncode\n```", (false, None)).is_none());
        let long = "word ".repeat(60);
        let entry = build(Kind::RoutineFailed, &bot, "t", &long, (true, Some("x"))).expect("entry");
        assert_eq!(entry["title"], "Walk's routine failed");
        assert!(entry["body"].as_str().expect("body").encode_utf16().count() <= BODY_MAX);
        assert!(!entry.contains_key("routine") && !entry.contains_key("pushLine"));
    }
}
