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

/// Why the destination of a rendered image cannot be read here: the text is not plain enough to promise
/// the answer a full CommonMark parse would give.
pub(super) struct Unsure;

/// An attachment tag on a line that continues a paragraph is inline HTML; anywhere else it opens an HTML block.
fn is_tag(line: &str) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    line.starts_with("<attached-file ") && line.ends_with("/>") && line.matches('<').count() == 1
}

/// `messageImageTargetAt` of pinned Node for text without code, other HTML, escapes, entities, titles or
/// definitions. `Ok(None)` means no image starts at that UTF-16 offset.
pub(super) fn image_target(text: &str, offset: u64) -> Result<Option<String>, Unsure> {
    let mut at = None;
    let mut units = 0u64;
    for (index, ch) in text.char_indices() {
        if units == offset {
            at = Some(index);
            break;
        }
        units += ch.len_utf16() as u64;
    }
    let Some(at) = at else {
        return Ok(None);
    };
    if !text[at..].starts_with('!') {
        return Ok(None);
    }
    let (mut plain, mut before) = (String::new(), String::new());
    let mut start = 0;
    let mut previous: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        if is_tag(line) {
            let inline = previous.is_some_and(|last| {
                last.chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '!')
            });
            if !inline && at >= start || (start..end).contains(&at) {
                return Err(Unsure);
            }
        } else {
            plain.push_str(line);
            if end <= at {
                before.push_str(line);
            } else if start < at {
                before.push_str(&line[..at - start]);
            }
        }
        previous = Some(line);
        start = end;
    }
    if plain.contains(['`', '<', '\\', '&', '~']) || plain.contains("]:") {
        return Err(Unsure);
    }
    if plain
        .lines()
        .any(|line| line.starts_with('\t') || line.starts_with("    "))
    {
        return Err(Unsure);
    }
    let paragraph = before.rsplit("\n\n").next().unwrap_or(&before);
    let balance = |open: char, close: char| {
        paragraph.matches(open).count() == paragraph.matches(close).count()
    };
    if !balance('[', ']') || !balance('(', ')') {
        return Err(Unsure);
    }
    let Some(inner) = text[at..].strip_prefix("![") else {
        return Err(Unsure);
    };
    let Some((alt, after)) = inner.split_once(']') else {
        return Err(Unsure);
    };
    if alt.contains(['[', '\n']) {
        return Err(Unsure);
    }
    let Some(after) = after.strip_prefix('(') else {
        return Err(Unsure);
    };
    let Some((dest, _)) = after.split_once(')') else {
        return Err(Unsure);
    };
    if dest.contains(['(', '[', ']', '"', '\'', '\n', ' ', '\t', '\r']) {
        return Err(Unsure);
    }
    Ok((!dest.is_empty()).then(|| dest.to_owned()))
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

    #[test]
    fn plain_images_are_read_and_anything_else_is_unsure() {
        let found = |text: &str, offset| image_target(text, offset).ok();
        assert_eq!(found("see ![a](p.png) ok", 4), Some(Some("p.png".into())));
        assert_eq!(found("see ![a](p.png) ok", 3), Some(None));
        assert_eq!(
            found("x\u{1F600} ![a](p.png)", 4),
            Some(Some("p.png".into()))
        );
        assert_eq!(found("![a]()", 0), Some(None));
        assert_eq!(found("![a](p.png)", 99), Some(None));
        assert!(found("`![a](p.png)`", 1).is_none());
        assert!(found("[![a](p.png)](q)", 1).is_none());
        assert!(found("![a ![b](c)](d)", 0).is_none());
        assert!(found("![a](p q.png)", 0).is_none());
        assert!(found("![a](p.png \"t\")", 0).is_none());
        assert!(found("![a][r]\n\n[r]: p.png", 0).is_none());
        let tag = "<attached-file path=\"p.png\" name=\"p.png\" />";
        assert_eq!(
            found(&format!("look ![a](p.png)\n{tag}"), 5),
            Some(Some("p.png".into()))
        );
        assert!(found(&format!("{tag}\n![a](p.png)"), tag.len() as u64 + 1).is_none());
        assert!(found(&format!("hi\n\n{tag}\n![a](p.png)"), tag.len() as u64 + 5).is_none());
    }
}
