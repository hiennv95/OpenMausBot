use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use url::Url;

const MAX_LENGTH: usize = 2048;

pub struct ThreadLink(String);

impl ThreadLink {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.encode_utf16().count() > MAX_LENGTH {
            return None;
        }
        let trimmed =
            raw.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
        let url = Url::parse(trimmed).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.as_str().encode_utf16().count() > MAX_LENGTH
        {
            return None;
        }
        Some(Self(url.into()))
    }

    pub(crate) fn set(&self, task: &mut Map<String, Value>) {
        task.insert("link".into(), json!(self.0));
        task.remove("linkAuto");
    }

    pub fn can_suggest(&self, task: &Map<String, Value>) -> bool {
        let auto = task.get("linkAuto").and_then(Value::as_bool);
        let link = task.get("link").and_then(Value::as_str);
        auto != Some(false)
            && (auto == Some(true) || link.is_none_or(str::is_empty))
            && link != Some(self.0.as_str())
    }

    pub fn suggest(&self, task: &mut Map<String, Value>) -> bool {
        if !self.can_suggest(task) {
            return false;
        }
        task.insert("link".into(), json!(self.0));
        task.insert("linkAuto".into(), Value::Bool(true));
        true
    }
}

pub fn last_change_request(text: &str) -> Option<&str> {
    static CHANGE_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"((?i-u:https?://(?:(?:www\.)?github\.com/[\w.-]+/[\w.-]+/pull/[0-9]+",
            r"|[\w.-]+(?::[0-9]+)?/[\w./-]+?/-/merge_requests/[0-9]+)))(?:[^A-Za-z0-9_-]|$)",
        ))
        .expect("change request link pattern")
    });
    CHANGE_REQUEST
        .captures_iter(text)
        .last()
        .and_then(|matched| matched.get(1))
        .map(|url| url.as_str())
}
