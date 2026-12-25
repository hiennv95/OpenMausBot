use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(15 * 60);
const MAX_AGE: Duration = Duration::from_secs(4 * 60 * 60);
const MAX_LINKS: usize = 512;
pub(super) const RANGE_MAX_BYTES: u64 = 8 * 1024 * 1024;

pub(super) const STREAMABLE: [&str; 11] = [
    "video/mp4",
    "video/webm",
    "video/quicktime",
    "video/x-m4v",
    "audio/mpeg",
    "audio/mp4",
    "audio/aac",
    "audio/wav",
    "audio/ogg",
    "audio/opus",
    "audio/flac",
];

pub(super) fn streamable(mime: &str) -> bool {
    STREAMABLE.contains(&mime)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Range {
    None,
    Unsatisfiable,
    Bytes(u64, u64),
}

fn number(digits: &str) -> u64 {
    digits.parse().unwrap_or(u64::MAX)
}

/// Pinned Node's `parseAudioRange`: only `a-b`, `a-` and `-n` are honoured.
pub(super) fn parse_range(header: Option<&str>, size: u64) -> Range {
    let Some(raw) = header.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Range::None;
    };
    let Some((start, end)) = raw
        .strip_prefix("bytes=")
        .and_then(|rest| rest.split_once('-'))
    else {
        return Range::None;
    };
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(start) || !digits(end) {
        return Range::None;
    }
    if start.is_empty() {
        if end.is_empty() {
            return Range::None;
        }
        let suffix = number(end);
        if suffix == 0 || size == 0 {
            return Range::Unsatisfiable;
        }
        return Range::Bytes(size.saturating_sub(suffix), size - 1);
    }
    let start = number(start);
    if start >= size {
        return Range::Unsatisfiable;
    }
    if end.is_empty() {
        return Range::Bytes(start, size - 1);
    }
    let end = number(end);
    if end < start {
        return Range::None;
    }
    Range::Bytes(start, end.min(size - 1))
}

pub(super) fn capped(range: Range) -> Range {
    match range {
        Range::Bytes(start, end) => Range::Bytes(start, end.min(start + RANGE_MAX_BYTES - 1)),
        other => other,
    }
}

struct Stored {
    id: String,
    thread: String,
    message: String,
    path: String,
    viewer: String,
    idle_until: Instant,
    expires_at: Instant,
}

impl Stored {
    fn live(&self, now: Instant) -> bool {
        now < self.idle_until && now < self.expires_at
    }
}

/// A `<video>` element cannot send the JSON body the route reads, so an authorised request is traded for an opaque id.
/// The id is not a bearer secret: each use needs the same viewer and every check runs again.
#[derive(Default)]
pub(super) struct Links(Mutex<VecDeque<Stored>>);

impl Links {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    pub(super) fn issue(
        &self,
        thread: &str,
        message: &str,
        path: &str,
        viewer: &str,
        now: Instant,
    ) -> Option<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let id = {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        };
        let mut links = self.0.lock().expect("media links");
        links.retain(|stored| stored.live(now));
        while links.len() >= MAX_LINKS {
            links.pop_front();
        }
        links.push_back(Stored {
            id: id.clone(),
            thread: thread.to_owned(),
            message: message.to_owned(),
            path: path.to_owned(),
            viewer: viewer.to_owned(),
            idle_until: now + IDLE,
            expires_at: now + MAX_AGE,
        });
        Some(id)
    }

    /// The path behind `id`, only for the same viewer on the same message; a use renews the idle limit.
    pub(super) fn path_of(
        &self,
        id: &str,
        thread: &str,
        message: &str,
        viewer: &str,
        now: Instant,
    ) -> Option<String> {
        let mut links = self.0.lock().expect("media links");
        let at = links.iter().position(|stored| stored.id == id)?;
        if !links[at].live(now) {
            links.remove(at);
            return None;
        }
        let stored = &mut links[at];
        if stored.thread != thread || stored.message != message || stored.viewer != viewer {
            return None;
        }
        stored.idle_until = now + IDLE;
        Some(stored.path.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_follow_pinned_node() {
        let r = |header: &str, size| parse_range(Some(header), size);
        assert_eq!(r("bytes=0-9", 100), Range::Bytes(0, 9));
        assert_eq!(r("bytes=95-", 100), Range::Bytes(95, 99));
        assert_eq!(r("bytes=-5", 100), Range::Bytes(95, 99));
        assert_eq!(r("bytes=-0", 100), Range::Unsatisfiable);
        assert_eq!(r("bytes=-5", 0), Range::Unsatisfiable);
        assert_eq!(r("bytes=200-300", 100), Range::Unsatisfiable);
        assert_eq!(r("bytes=5-2", 100), Range::None);
        assert_eq!(r("bytes=0-9,20-29", 100), Range::None);
        assert_eq!(r("bytes=-", 100), Range::None);
        assert_eq!(r("items=0-1", 100), Range::None);
        assert_eq!(
            r("bytes=0-999999999999999999999999", 100),
            Range::Bytes(0, 99)
        );
        assert_eq!(parse_range(None, 100), Range::None);
        assert_eq!(
            capped(Range::Bytes(10, u64::MAX)),
            Range::Bytes(10, 10 + RANGE_MAX_BYTES - 1)
        );
    }

    #[test]
    fn a_link_serves_only_its_viewer_message_and_age() {
        let links = Links::new();
        let start = Instant::now();
        let id = links.issue("t", "m", "a.mp4", "loopback", start).unwrap();
        let use_at = |viewer: &str, message: &str, at| links.path_of(&id, "t", message, viewer, at);
        assert_eq!(use_at("session:1", "m", start), None);
        assert_eq!(use_at("loopback", "n", start), None);
        assert_eq!(use_at("loopback", "m", start).as_deref(), Some("a.mp4"));
        let late = start + Duration::from_secs(14 * 60);
        assert!(use_at("loopback", "m", late).is_some());
        let later = late + Duration::from_secs(14 * 60);
        assert!(use_at("loopback", "m", later).is_some());
        assert!(use_at("loopback", "m", start + MAX_AGE).is_none());
        assert!(use_at("loopback", "m", start).is_none());
    }
}
