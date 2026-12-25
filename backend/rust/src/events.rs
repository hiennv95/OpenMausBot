use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::VecDeque;

const MAX_FRAMES: usize = 500;
const MAX_CHARS: usize = 8_000_000;
/// What a connected stream may fall behind by before it is cut loose: the bytes pinned Node buffers for a socket.
const MAX_BEHIND_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BotFrameForm {
    Thread,
    Whole,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayFrame {
    pub seq: u64,
    pub kind: String,
    pub json: Option<String>,
    pub client_json: Option<String>,
    /// Never read: the upstream budget charges a frame's payload object as a second copy of its serialization, so
    /// its presence alone is what counts.
    pub payload: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<BotFrameForm>,
}

impl ReplayFrame {
    fn wire_bytes(&self) -> usize {
        self.json.as_deref().map_or(0, str::len)
    }

    fn retained_chars(&self) -> usize {
        // The upstream budget counts JavaScript string length in UTF-16 code units.
        let chars = self
            .json
            .as_deref()
            .map_or(0, |text| text.encode_utf16().count());
        let client_chars = if self.client_json == self.json {
            0
        } else {
            self.client_json
                .as_deref()
                .map_or(0, |text| text.encode_utf16().count())
        };
        chars + client_chars + if self.payload.is_some() { chars } else { 0 }
    }
}

pub struct ReplayBuffer {
    frames: VecDeque<(ReplayFrame, usize)>,
    chars: usize,
    bytes: usize,
    /// Past the replay window, for streams already connected.
    older: VecDeque<ReplayFrame>,
    older_bytes: usize,
    max_frames: usize,
    max_chars: usize,
}

impl Default for ReplayBuffer {
    fn default() -> Self {
        Self::with_limits(MAX_FRAMES, MAX_CHARS)
    }
}

impl ReplayBuffer {
    pub fn with_limits(max_frames: usize, max_chars: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            chars: 0,
            bytes: 0,
            older: VecDeque::new(),
            older_bytes: 0,
            max_frames,
            max_chars,
        }
    }

    pub fn push(&mut self, mut frame: ReplayFrame) {
        if matches!(frame.kind.as_str(), "screen" | "power") {
            frame.json = None;
            frame.client_json = None;
            frame.payload = None;
        }
        let chars = frame.retained_chars();
        self.chars += chars;
        self.bytes += frame.wire_bytes();
        self.frames.push_back((frame, chars));
        while self.frames.len() > 1
            && (self.frames.len() > self.max_frames || self.chars > self.max_chars)
        {
            if let Some((frame, evicted_chars)) = self.frames.pop_front() {
                let bytes = frame.wire_bytes();
                self.chars -= evicted_chars;
                self.bytes -= bytes;
                self.older_bytes += bytes;
                self.older.push_back(frame);
            }
        }
        while self.older_bytes + self.bytes > MAX_BEHIND_BYTES
            && let Some(dropped) = self.older.pop_front()
        {
            self.older_bytes -= dropped.wire_bytes();
        }
    }

    /// Sequence coverage for a cursor already validated against this stream's ID.
    pub fn can_resume_from(&self, since: u64, last_seq: u64) -> bool {
        since <= last_seq
            && self.frames.front().map_or(since == last_seq, |(frame, _)| {
                frame.seq <= since.saturating_add(1)
            })
    }

    /// Whether every frame after `since` is still here for a stream already connected.
    pub fn can_follow_from(&self, since: u64, last_seq: u64) -> bool {
        self.can_resume_from(since, last_seq)
            || self
                .older
                .front()
                .is_some_and(|frame| frame.seq <= since.saturating_add(1))
    }

    /// The frames after `since`, oldest first.
    pub fn after(&self, since: u64) -> impl Iterator<Item = &ReplayFrame> {
        let older = self.older.partition_point(|frame| frame.seq <= since);
        let recent = self.frames.partition_point(|(frame, _)| frame.seq <= since);
        self.older
            .range(older..)
            .chain(self.frames.range(recent..).map(|(frame, _)| frame))
    }

    pub fn iter(&self) -> impl Iterator<Item = &ReplayFrame> {
        self.frames.iter().map(|(frame, _)| frame)
    }
}

/// Whether a frame reaches a stream, mirroring the pinned Node `streamFor`
/// rule: a frame without a person reaches every stream, while a frame for
/// one person reaches only that person's streams.
pub fn delivers_to(frame_person: Option<&str>, stream_person: Option<&str>) -> bool {
    match frame_person {
        None => true,
        Some(person) => stream_person.is_some_and(|viewer| viewer == person),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_frame(seq: u64, json: &str) -> ReplayFrame {
        ReplayFrame {
            seq,
            kind: "message".into(),
            json: Some(json.into()),
            client_json: None,
            payload: None,
            person: None,
            frames: None,
        }
    }

    #[test]
    fn person_frames_reach_only_that_persons_streams() {
        assert!(delivers_to(None, None));
        assert!(delivers_to(None, Some("p_ada")));
        assert!(delivers_to(Some("p_ada"), Some("p_ada")));
        assert!(!delivers_to(Some("p_ada"), None));
        assert!(!delivers_to(Some("p_ada"), Some("p_ben")));
        assert!(!delivers_to(Some("p_ada"), Some("")));
    }

    #[test]
    fn a_connected_stream_may_fall_behind_by_size_not_by_frame_count() {
        let mut buffer = ReplayBuffer::default();
        for seq in 1..=2_600 {
            buffer.push(text_frame(seq, "{}"));
        }
        assert!(!buffer.can_resume_from(3, 2_600));
        assert!(buffer.can_follow_from(3, 2_600));
        assert!(buffer.after(3).map(|frame| frame.seq).eq(4..=2_600));
        for seq in 2_601..=2_605 {
            buffer.push(text_frame(seq, &"x".repeat(1024 * 1024)));
        }
        assert!(!buffer.can_follow_from(3, 2_605));
        assert!(buffer.can_follow_from(2_605, 2_605));
    }

    #[test]
    fn a_connected_stream_may_fall_behind_by_as_many_bytes_as_node_buffers() {
        let frame = |seq| ReplayFrame {
            payload: Some(Map::new()),
            ..text_frame(seq, &"x".repeat(1000))
        };
        let mut buffer = ReplayBuffer::default();
        for seq in 1..=4_000 {
            buffer.push(frame(seq));
        }
        assert!(buffer.can_follow_from(3, 4_000));
        for seq in 4_001..=4_300 {
            buffer.push(frame(seq));
        }
        assert!(!buffer.can_follow_from(3, 4_300));
        assert!(buffer.can_follow_from(300, 4_300));
    }

    #[test]
    fn eviction_keeps_the_upstream_frame_and_char_budgets() {
        let mut buffer = ReplayBuffer::default();
        for seq in 1..=600 {
            buffer.push(text_frame(seq, "{}"));
        }
        let kept: Vec<u64> = buffer.iter().map(|frame| frame.seq).collect();
        assert_eq!(kept.len(), MAX_FRAMES);
        assert_eq!(kept[0], 101);
        assert!(!buffer.can_resume_from(0, 600));
        assert!(buffer.can_resume_from(599, 600));

        let mut budgeted = ReplayBuffer::with_limits(500, 1_000);
        for seq in 1..=3 {
            budgeted.push(text_frame(seq, &"x".repeat(400)));
        }
        let kept: Vec<u64> = budgeted.iter().map(|frame| frame.seq).collect();
        assert_eq!(kept, [2, 3]);
        assert!(!budgeted.can_resume_from(0, 3));
        assert!(budgeted.can_resume_from(1, 3));
    }
}
