//! A routine as a person asked for it, checked and cleaned as pinned Node's `sanitizeInput` does, for the routines this
//! backend keeps: one bot's, run on this computer, without attachments, checks, scripts or a model of their own.

use super::object::{JsObject, truthy};
use super::schedule::{Refused, clean_schedule};
use super::{js_json_number, js_to_number, js_to_string, safe_integer};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const PUSH_LINE_MAX: usize = 100;
const MAX_ATTACHMENTS: usize = 50;
const RUN_LIMIT_MIN: f64 = 5.0;
const RUN_LIMIT_MAX: f64 = 1_440.0;
const CHECK_APPS: [&str; 3] = ["gmail", "outlook", "googlecalendar"];

fn error(message: &str) -> Refused {
    Refused::Status(500, message.to_owned())
}

/// `String.prototype.slice(0, units)`; a cut inside a surrogate pair would keep half a character, which this backend
/// cannot write as Node does.
fn cut(text: &str, units: usize) -> Result<String, Refused> {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > units {
            if used < units {
                return Err(Refused::Unsupported("a text cut inside a character"));
            }
            break;
        }
        used += width;
        out.push(c);
    }
    Ok(out)
}

/// `String(value ?? "").trim()`.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(value) => crate::js_data::trim(&js_to_string(value)).to_owned(),
    }
}

static CONTROLS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Cc}\x{2028}\x{2029}]+").expect("pattern"));
static SAYS_SOMETHING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}\p{P}\p{S}]").expect("pattern"));

/// `routinePushLine`: one line of at most 100 characters that says something, or none.
pub fn push_line(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let spaced = CONTROLS.replace_all(text, " ");
    let line: String = crate::js_data::trim(&spaced)
        .chars()
        .take(PUSH_LINE_MAX)
        .collect();
    let line = line
        .trim_end_matches(crate::js_data::is_whitespace)
        .to_owned();
    SAYS_SOMETHING.is_match(&line).then_some(line)
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn ends_path(c: char) -> bool {
    crate::js_data::is_whitespace(c) || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | ')' | ']')
}

#[derive(Clone, Copy, PartialEq)]
pub enum Platform {
    Windows,
    Mac,
    Linux,
}

impl Platform {
    pub fn here() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Mac => "macOS",
            Self::Linux => "Linux",
        }
    }
}

/// The start of a path for another system at `at`, and where its fixed part ends; the rest runs to `ends_path`.
fn windows_path_at(chars: &[char], at: usize) -> Option<usize> {
    if at > 0 && (is_word(chars[at - 1]) || matches!(chars[at - 1], '/' | '\\' | ':')) {
        return None;
    }
    let c = |i: usize| chars.get(i).copied();
    if c(at).is_some_and(|c| c.is_ascii_alphabetic())
        && c(at + 1) == Some(':')
        && matches!(c(at + 2), Some('\\' | '/'))
        && !matches!(c(at + 3), Some('\\' | '/'))
    {
        return Some(at + 3);
    }
    if c(at) == Some('\\') && c(at + 1) == Some('\\') {
        let mut end = at + 2;
        while c(end).is_some_and(|c| is_word(c) || matches!(c, '.' | '$' | '-')) {
            end += 1;
        }
        if end > at + 2 && c(end) == Some('\\') {
            return Some(end + 1);
        }
    }
    None
}

fn rooted_path_at(chars: &[char], at: usize, roots: &[&str]) -> Option<usize> {
    if at > 0
        && (is_word(chars[at - 1]) || matches!(chars[at - 1], '.' | '~' | ':' | '/' | '\\' | '-'))
    {
        return None;
    }
    roots.iter().find_map(|root| {
        let root: Vec<char> = root.chars().collect();
        chars
            .get(at..at + root.len())
            .filter(|seen| *seen == root.as_slice())
            .map(|_| at + root.len())
    })
}

/// `foreignPaths`: absolute paths written for another system, at most three.
pub fn foreign_paths(texts: &[&str], platform: Platform) -> Vec<String> {
    type Finder = fn(&[char], usize) -> Option<usize>;
    let windows: Finder = windows_path_at;
    let mac: Finder = |chars, at| rooted_path_at(chars, at, &["/Users/", "/Volumes/"]);
    let linux: Finder = |chars, at| rooted_path_at(chars, at, &["/home/"]);
    let finders = match platform {
        Platform::Windows => [mac, linux],
        Platform::Mac => [windows, linux],
        Platform::Linux => [windows, mac],
    };
    let mut found: Vec<String> = Vec::new();
    for text in texts {
        let chars: Vec<char> = text.chars().collect();
        for finder in finders {
            let mut at = 0;
            while at < chars.len() {
                let Some(mut end) = finder(&chars, at) else {
                    at += 1;
                    continue;
                };
                while end < chars.len() && !ends_path(chars[end]) {
                    end += 1;
                }
                let matched: String = chars[at..end].iter().collect();
                let trimmed = matched.trim_end_matches(['.', ',', ';', ':']).to_owned();
                if !found.contains(&trimmed) {
                    found.push(trimmed);
                }
                at = if end > at { end } else { at + 1 };
            }
        }
    }
    found.truncate(3);
    found
}

/// `routineHostWarning`.
pub fn host_warning(prompt: &str, run_on: &str, platform: Platform) -> Option<String> {
    let host = if run_on == "cloud" {
        Platform::Linux
    } else {
        platform
    };
    let foreign = foreign_paths(&[prompt], host);
    if foreign.is_empty() {
        return None;
    }
    let them = if foreign.len() > 1 { "them" } else { "it" };
    Some(format!(
        "This routine names {}, which cannot exist on the {} computer that runs it. Change {them} to a path on that computer, or attach the file to the routine.",
        foreign.join(", "),
        host.name()
    ))
}

fn runs_once(schedule: &Value) -> bool {
    schedule["type"] == "once"
        || (schedule["type"] == "limit_reset" && schedule["repeat"] != "every_reset")
}

fn check_accounts_shape(value: &Value) -> bool {
    value.as_object().is_some_and(|accounts| {
        accounts.iter().all(|(app, id)| {
            CHECK_APPS.contains(&app.as_str())
                && id.as_str().is_some_and(|id| {
                    let mut chars = id.chars();
                    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
                        && id.len() <= 128
                        && chars.all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
                        })
                })
        })
    })
}

/// `cleanRoutineBots`: more than one bot is a routine this backend does not keep.
fn several_bots(bot_id: &str, bot_ids: Option<&Value>) -> bool {
    let Some(Value::Array(ids)) = bot_ids else {
        return false;
    };
    ids.iter()
        .filter_map(Value::as_str)
        .map(crate::js_data::trim)
        .any(|id| !id.is_empty() && id != bot_id)
}

/// `sanitizeInput(input, after, kept = undefined, creating)`. `input` gives a field, None for `undefined`.
pub fn sanitize(
    input: &dyn Fn(&str) -> Option<Value>,
    after: f64,
    creating: bool,
) -> Result<JsObject, Refused> {
    let name = cut(&text_of(input("name").as_ref()), 80)?;
    let prompt = cut(&text_of(input("prompt").as_ref()), 20_000)?;
    let bot_id = text_of(input("botId").as_ref());
    if name.is_empty() {
        return Err(error("Give the routine a name"));
    }
    if prompt.is_empty() {
        return Err(error("Tell the bot what to do"));
    }
    if bot_id.is_empty() {
        return Err(error("Choose a bot"));
    }
    let target = input("target").unwrap_or_else(|| "bot".into());
    if target != "bot" && target != "room-goal" && target != "room-message" {
        return Err(error("Choose a valid routine target"));
    }
    if target != "bot" {
        return Err(Refused::Unsupported("room routines"));
    }
    if input("useLentComputer") == Some(Value::Bool(true)) {
        return Err(Refused::Unsupported("a lent computer"));
    }
    let run_on = input("runOn").unwrap_or_else(|| "maus".into());
    if run_on != "maus" && run_on != "cloud" {
        return Err(error("Choose where this routine runs"));
    }
    match input("attachments") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) if items.len() <= MAX_ATTACHMENTS => {
            if !items.is_empty() {
                return Err(Refused::Unsupported("attachments"));
            }
        }
        Some(_) => {
            return Err(error(&format!(
                "Add no more than {MAX_ATTACHMENTS} attachments"
            )));
        }
    }
    let timeout = match input("timeoutMinutes") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_f64().filter(|n| {
            value.is_number() && n.fract() == 0.0 && (RUN_LIMIT_MIN..=RUN_LIMIT_MAX).contains(n)
        }) {
            Some(minutes) => Some(minutes),
            None => {
                return Err(error(&format!(
                    "Run limit must be a whole number from {RUN_LIMIT_MIN} to {RUN_LIMIT_MAX} minutes"
                )));
            }
        },
    };
    if run_on == "cloud" {
        return Err(Refused::Unsupported("cloud routines"));
    }
    let continuity = input("continuity") == Some(Value::Bool(true));
    if let Some(overlap) = input("overlap") {
        if overlap != "skip" && overlap != "queue" {
            return Err(error("Choose skip or queue for overlapping runs"));
        }
    }
    let mut same_conversation = input("sameConversation") == Some(Value::Bool(true));
    if input("modelSelection").is_some_and(|model| !model.is_null()) {
        return Err(Refused::Unsupported("a routine model"));
    }
    let schedule = clean_schedule(&input("schedule").unwrap_or(Value::Null), after)?;
    if schedule["type"] == "event" {
        let several = input("botIds").is_some_and(|ids| match ids {
            Value::Array(items) => items.len() > 1,
            Value::String(text) => text.encode_utf16().count() > 1,
            _ => false,
        });
        if !truthy(input("script").as_ref()) || truthy(input("runOnStartup").as_ref()) || several {
            return Err(error(
                "Event automations require a script, one bot, and no startup run",
            ));
        }
        return Err(Refused::Unsupported("scripts"));
    }
    if schedule["type"] == "limit_reset" {
        return Err(Refused::Unsupported("limit-reset schedules"));
    }
    let checks = input("checks").filter(|checks| {
        !checks.is_null() && checks.as_array().is_none_or(|list| !list.is_empty())
    });
    if checks.is_some() {
        return Err(Refused::Unsupported("checks"));
    }
    if let Some(accounts) = input("accounts").filter(|accounts| !accounts.is_null()) {
        if !check_accounts_shape(&accounts) {
            return Err(error(
                "Choose a connected account for each app this routine reads",
            ));
        }
    }
    for (field, what) in [
        ("script", "scripts"),
        ("access", "read-and-draft access"),
        ("deliver", "the daily brief"),
        ("computer", "a chosen computer"),
    ] {
        if input(field).is_some_and(|value| !value.is_null()) {
            return Err(Refused::Unsupported(what));
        }
    }
    if several_bots(&bot_id, input("botIds").as_ref()) {
        return Err(Refused::Unsupported("routines for several bots"));
    }
    if creating && input("sameConversation").is_none() {
        same_conversation = !runs_once(&schedule) && schedule["type"] != "limit_reset";
    }
    let duration = {
        let asked = input("durationMinutes").map_or(f64::NAN, |value| js_to_number(&value));
        let asked = if asked.is_nan() || asked == 0.0 {
            30.0
        } else {
            asked
        };
        (asked + 0.5).floor().clamp(5.0, 240.0)
    };
    let mut clean = JsObject::default();
    clean.set("name", Some(name.into()));
    clean.set("prompt", Some(prompt.into()));
    clean.set("target", Some("bot".into()));
    clean.set("botId", Some(bot_id.into()));
    clean.set("groupId", None);
    clean.set("runOn", Some("maus".into()));
    clean.set(
        "enabled",
        Some(Value::Bool(input("enabled") != Some(Value::Bool(false)))),
    );
    clean.set("schedule", Some(schedule.clone()));
    clean.set("durationMinutes", Some(js_json_number(duration)));
    if let Some(minutes) = timeout {
        clean.set("timeoutMinutes", Some(js_json_number(minutes)));
    }
    clean.set("attachments", Some(json!([])));
    if continuity {
        clean.set("continuity", Some(Value::Bool(true)));
    }
    if same_conversation {
        clean.set("sameConversation", Some(Value::Bool(true)));
    }
    if input("overlap") == Some("queue".into()) {
        clean.set("overlap", Some("queue".into()));
    }
    if input("runOnStartup") == Some(Value::Bool(true)) && !runs_once(&schedule) {
        clean.set("runOnStartup", Some(Value::Bool(true)));
    }
    clean.set(
        "pushLine",
        push_line(input("pushLine").as_ref()).map(Value::from),
    );
    Ok(clean)
}

/// Whether a saved number is a whole millisecond time Node would keep.
pub fn instant(value: Option<&Value>) -> bool {
    value.and_then(safe_integer).is_some_and(|n| n >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_lines_and_foreign_paths_follow_node() {
        assert_eq!(
            push_line(Some(&json!("  a\u{0}\nb  "))),
            Some("a b".to_owned())
        );
        assert_eq!(push_line(Some(&json!("   "))), None);
        assert_eq!(push_line(Some(&json!(5))), None);
        let found = foreign_paths(
            &[r"read C:\Users\x\a.txt, then /home/ann/b. And x/home/no and \\srv\share\f"],
            Platform::Mac,
        );
        assert_eq!(
            found,
            [r"C:\Users\x\a.txt", r"\\srv\share\f", "/home/ann/b"]
        );
        assert!(host_warning("open /Users/me/x", "maus", Platform::Mac).is_none());
        assert!(host_warning("open /Users/me/x", "cloud", Platform::Mac).is_some());
    }
}
