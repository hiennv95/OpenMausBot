//! The internal tools that change one of the calling bot's own conversations.

use serde_json::Value;

/// What a conversation is to the bot that speaks in it.
pub enum Conversation {
    /// One of the bot's own threads; `automation` is a routine's run or its results.
    Own { title: String, automation: bool },
    /// A room, or a room's thread: not modelled here.
    Room,
    /// Neither.
    Other,
}

/// Where a bot's own conversation is changed from its turn.
pub trait EditSource: Send + Sync {
    fn conversation(&self, bot: &str, thread: &str) -> Conversation;

    /// `POST /api/internal/thread-title` once the body is read: rename the conversation `thread` of `bot` to `title`
    /// (whitespace already folded and trimmed, not empty). Returns the status and body. Blocking.
    fn rename(&self, bot: &str, thread: &str, title: &str) -> (u16, Value);
}

/// `title.replace(/\s+/g, " ").trim()` with JavaScript's whitespace.
pub fn folded_title(raw: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for character in raw.chars() {
        if super::roster::is_js_space(character) {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(character);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::folded_title;

    #[test]
    fn folds_runs_of_space_and_trims() {
        assert_eq!(folded_title("  a \n\t b\u{a0}\u{feff} c  "), "a b c");
        assert_eq!(folded_title(" \u{2028} "), "");
        assert_eq!(folded_title("x"), "x");
    }
}
