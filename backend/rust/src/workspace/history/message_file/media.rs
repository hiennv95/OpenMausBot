use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(15 * 60);
const MAX_AGE: Duration = Duration::from_secs(4 * 60 * 60);
const MAX_LINKS: usize = 512;
const RANGE_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// What the chat's players accept (server/message-media-links.ts `STREAMABLE_MEDIA_MIMES`).
pub(super) fn streamable(mime: &str) -> bool {
    matches!(
        mime,
        "video/mp4"
            | "video/webm"
            | "video/quicktime"
            | "video/x-m4v"
            | "audio/mpeg"
            | "audio/mp4"
            | "audio/aac"
            | "audio/wav"
            | "audio/ogg"
            | "audio/opus"
            | "audio/flac"
    )
}

#[derive(Clone)]
pub(super) struct Grant {
    pub thread: String,
    pub message: String,
    pub path: String,
    pub entry: Option<String>,
}

struct Stored {
    grant: Grant,
    viewer: String,
    idle_until: Instant,
    expires_at: Instant,
}

/// Pinned Node's `MessageMediaLinks`: a `<video>` element can only GET, so a POST trades its body for an opaque id that
/// the same viewer may use on the same message, with every check run again on what it stands for.
#[derive(Default)]
pub(in crate::workspace) struct MediaLinks {
    grants: Mutex<Vec<(String, Stored)>>,
}

impl MediaLinks {
    pub(super) fn issue(&self, grant: Grant, viewer: String) -> Option<String> {
        let now = Instant::now();
        let mut grants = self.grants.lock().expect("media links lock");
        grants.retain(|(_, stored)| now < stored.idle_until && now < stored.expires_at);
        if grants.len() >= MAX_LINKS {
            let over = grants.len() + 1 - MAX_LINKS;
            grants.drain(..over);
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let id = URL_SAFE_NO_PAD.encode(bytes);
        grants.push((
            id.clone(),
            Stored {
                grant,
                viewer,
                idle_until: now + IDLE,
                expires_at: now + MAX_AGE,
            },
        ));
        Some(id)
    }

    pub(super) fn redeem(
        &self,
        id: &str,
        thread: &str,
        message: &str,
        viewer: &str,
    ) -> Option<Grant> {
        let now = Instant::now();
        let mut grants = self.grants.lock().expect("media links lock");
        let at = grants.iter().position(|(key, _)| key == id)?;
        let stored = &mut grants[at].1;
        if now >= stored.idle_until || now >= stored.expires_at {
            grants.remove(at);
            return None;
        }
        if stored.grant.thread != thread
            || stored.grant.message != message
            || stored.viewer != viewer
        {
            return None;
        }
        stored.idle_until = now + IDLE;
        Some(stored.grant.clone())
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Range {
    None,
    Unsatisfiable,
    Bytes(u64, u64),
}

/// Pinned Node's `parseAudioRange` then `cappedMediaRange`: only `a-b`, `a-` and `-n` are honoured, at most 8 MiB.
pub(super) fn range(header: Option<&str>, size: u64) -> Range {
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
    let number = |part: &str| part.parse::<f64>().unwrap_or(f64::INFINITY);
    let size_f = size as f64;
    let (start, end) = if start.is_empty() {
        if end.is_empty() {
            return Range::None;
        }
        let suffix = number(end);
        if suffix == 0.0 || size == 0 {
            return Range::Unsatisfiable;
        }
        ((size_f - suffix).max(0.0), size_f - 1.0)
    } else {
        let start = number(start);
        if start >= size_f {
            return Range::Unsatisfiable;
        }
        if end.is_empty() {
            (start, size_f - 1.0)
        } else {
            let end = number(end);
            if end < start {
                return Range::None;
            }
            (start, end.min(size_f - 1.0))
        }
    };
    let (start, end) = (start as u64, end as u64);
    Range::Bytes(start, end.min(start + RANGE_MAX_BYTES - 1))
}

#[cfg(test)]
mod tests {
    use super::{Range, range};

    #[test]
    fn ranges_follow_node_and_are_capped() {
        assert_eq!(range(None, 10), Range::None);
        assert_eq!(range(Some("bytes=2-4"), 10), Range::Bytes(2, 4));
        assert_eq!(range(Some(" bytes=2- "), 10), Range::Bytes(2, 9));
        assert_eq!(range(Some("bytes=-3"), 10), Range::Bytes(7, 9));
        assert_eq!(range(Some("bytes=-30"), 10), Range::Bytes(0, 9));
        assert_eq!(range(Some("bytes=-0"), 10), Range::Unsatisfiable);
        assert_eq!(range(Some("bytes=-"), 10), Range::None);
        assert_eq!(range(Some("bytes=10-"), 10), Range::Unsatisfiable);
        assert_eq!(range(Some("bytes=5-2"), 10), Range::None);
        assert_eq!(range(Some("bytes=0-1,3-4"), 10), Range::None);
        assert_eq!(range(Some("items=0-1"), 10), Range::None);
        assert_eq!(range(Some("bytes=0-"), 0), Range::Unsatisfiable);
        assert_eq!(
            range(Some("bytes=0-"), 100 << 20),
            Range::Bytes(0, (8 << 20) - 1)
        );
    }
}
