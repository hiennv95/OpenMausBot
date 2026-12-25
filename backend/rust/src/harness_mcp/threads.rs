//! The internal routes a bot's turn lists, names, files and closes threads through (pinned Node's
//! `routes/internal-threads.ts`), and the ones it makes, changes and posts into rooms through. The backend that owns the conversations implements `ThreadSource`.

use std::collections::HashSet;
use std::sync::LazyLock;

use axum::http::Method;
use serde_json::Value;

use super::handoff::{Answered, Calling};
use super::roster::is_js_space;

pub const PAGE: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadCall {
    List {
        page: u64,
    },
    /// `start_thread`.
    Open,
    Title,
    Main,
    Folders,
    NewFolder,
    MoveToFolder,
    Close {
        thread: String,
    },
    CreateRoom,
    ManageRoom,
    PostToRoom,
}

impl ThreadCall {
    pub fn of(method: &Method, path: &str, query: &[(String, String)]) -> Option<Self> {
        let rest = path.strip_prefix("/api/internal/")?;
        if method == Method::GET {
            return match rest {
                "threads" => Some(Self::List { page: page(query) }),
                "folders" => Some(Self::Folders),
                _ => None,
            };
        }
        if method != Method::POST {
            return None;
        }
        match rest {
            "threads" => Some(Self::Open),
            "thread-title" => Some(Self::Title),
            "main-thread" => Some(Self::Main),
            "folders" => Some(Self::NewFolder),
            "folders/move" => Some(Self::MoveToFolder),
            "create-room" => Some(Self::CreateRoom),
            "manage-room" => Some(Self::ManageRoom),
            "post-to-room" => Some(Self::PostToRoom),
            _ => {
                let thread = rest.strip_prefix("threads/")?.strip_suffix("/close")?;
                word(thread).then(|| Self::Close {
                    thread: thread.to_owned(),
                })
            }
        }
    }

    pub fn writes(&self) -> bool {
        !matches!(self, Self::List { .. } | Self::Folders)
    }
}

fn word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn page(query: &[(String, String)]) -> u64 {
    let asked = query
        .iter()
        .find(|(name, _)| name == "page")
        .map_or(0.0, |(_, value)| crate::js_data::number(value));
    if asked.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&asked) {
        asked as u64
    } else {
        1
    }
}

/// Where a turn's threads are read and changed. The bot and conversation come from the turn's capability alone.
pub trait ThreadSource: Send + Sync {
    /// Why the calling conversation may not make this call at all, answered before its body is read.
    fn refusal(&self, calling: &Calling, call: &ThreadCall) -> Option<(u16, Value)>;
    fn answer(&self, calling: Calling, call: ThreadCall, body: Value) -> Answered<'_>;
}

/// `title.replace(/\s+/g, " ").trim()` with JavaScript's whitespace.
pub fn folded_title(raw: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for character in raw.chars() {
        if is_js_space(character) {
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

/// `isProjectEmoji`: one emoji, as Unicode 17's RGI set and pinned Node's pattern take it.
pub fn is_project_emoji(text: &str) -> bool {
    static KNOWN: LazyLock<HashSet<&str>> =
        LazyLock::new(|| include_str!("project_emoji.txt").lines().collect());
    !text.is_empty() && KNOWN.contains(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_runs_of_space_and_trims() {
        assert_eq!(folded_title("  a \n\t b\u{a0}\u{feff} c  "), "a b c");
        assert_eq!(folded_title(" \u{2028} "), "");
        assert_eq!(folded_title("x"), "x");
    }

    #[test]
    fn a_folder_takes_one_emoji_and_nothing_else() {
        for yes in ["📁", "❤️", "👍🏽", "🇻🇳", "1️⃣", "👩‍👩‍👧‍👦", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "❤"]
        {
            assert!(is_project_emoji(yes), "{yes}");
        }
        for no in ["", "a", "1", "🏽", "🇻", "📁📁", "📁 ", "\n"] {
            assert!(!is_project_emoji(no), "{no:?}");
        }
    }

    #[test]
    fn only_the_pinned_paths_are_thread_calls() {
        let of = |method: Method, path: &str| ThreadCall::of(&method, path, &[]);
        assert_eq!(
            of(Method::POST, "/api/internal/threads/a-1/close"),
            Some(ThreadCall::Close {
                thread: "a-1".into()
            })
        );
        for (method, path) in [
            (Method::GET, "/api/internal/threads/a/close"),
            (Method::POST, "/api/internal/threads//close"),
            (Method::POST, "/api/internal/threads/a/b/close"),
            (Method::POST, "/api/internal/threads/%2e/close"),
            (Method::PUT, "/api/internal/threads"),
            (Method::GET, "/api/internal/thread-title"),
            (Method::DELETE, "/api/internal/folders"),
        ] {
            assert_eq!(of(method, path), None, "{path}");
        }
        let paged = |value: &str| page(&[("page".into(), value.into())]);
        assert_eq!(
            [
                paged("2"),
                paged(" 3 "),
                paged("0"),
                paged("-1"),
                paged("1.5"),
                paged("x")
            ],
            [2, 3, 1, 1, 1, 1]
        );
    }
}
