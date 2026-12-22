//! Short-lived overflow for agents tool results, as pinned Node's `tool-results.ts` keeps it: owned by a bot and a
//! conversation together, cut and expired by the same limits, offsets counted in UTF-16 units.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const PREVIEW_UNITS: usize = 16_000;
pub const MAX_UNITS: usize = 128 * 1024;
const TTL_MS: u64 = 60 * 60_000;
const MAX_RESULTS: usize = 128;
const MAX_RESULTS_PER_OWNER: usize = 16;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_OWNER_BYTES: usize = 2 * 1024 * 1024;

pub struct Saved {
    pub id: String,
    pub length: usize,
    pub truncated: bool,
    pub expires_at: u64,
}

pub struct Page {
    pub id: String,
    pub text: String,
    pub offset: usize,
    pub next_offset: usize,
    pub length: usize,
    pub truncated: bool,
    pub expires_at: u64,
}

struct Entry {
    id: String,
    bot_id: String,
    thread_id: String,
    text: Vec<u16>,
    bytes: usize,
    expires_at: u64,
    truncated: bool,
}

#[derive(Default)]
pub struct ToolResults {
    entries: Mutex<Vec<Entry>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// `toolResultPrefix`: the first `units` UTF-16 units, without a lone high surrogate at the cut.
pub(super) fn prefix(text: &[u16], units: usize) -> &[u16] {
    let cut = &text[..text.len().min(units)];
    match cut.last() {
        Some(last) if (0xd800..=0xdbff).contains(last) => &cut[..cut.len() - 1],
        _ => cut,
    }
}

impl ToolResults {
    pub fn save(&self, bot_id: &str, thread_id: &str, text: &str, truncated: bool) -> Saved {
        self.save_at(now_ms(), bot_id, thread_id, text, truncated)
    }

    pub fn read(&self, bot_id: &str, thread_id: &str, id: &str, offset: usize) -> Option<Page> {
        self.read_at(now_ms(), bot_id, thread_id, id, offset)
    }

    fn save_at(
        &self,
        now: u64,
        bot_id: &str,
        thread_id: &str,
        text: &str,
        truncated: bool,
    ) -> Saved {
        let redacted: Vec<u16> = crate::template_privacy::redact_credentials(text, &[])
            .encode_utf16()
            .collect();
        let bounded = prefix(&redacted, MAX_UNITS).to_vec();
        let entry = Entry {
            id: format!("r-{}", uuid::Uuid::new_v4()),
            bot_id: bot_id.to_owned(),
            thread_id: thread_id.to_owned(),
            bytes: String::from_utf16_lossy(&bounded).len(),
            expires_at: now + TTL_MS,
            truncated: truncated || bounded.len() < redacted.len(),
            text: bounded,
        };
        let saved = Saved {
            id: entry.id.clone(),
            length: entry.text.len(),
            truncated: entry.truncated,
            expires_at: entry.expires_at,
        };
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|entry| entry.expires_at > now);
        entries.push(entry);
        for own_only in [true, false] {
            let owned = |entry: &Entry| {
                !own_only || (entry.bot_id == bot_id && entry.thread_id == thread_id)
            };
            let (max_bytes, max_count) = if own_only {
                (MAX_OWNER_BYTES, MAX_RESULTS_PER_OWNER)
            } else {
                (MAX_BYTES, MAX_RESULTS)
            };
            let mut bytes: usize = entries
                .iter()
                .filter(|entry| owned(entry))
                .map(|entry| entry.bytes)
                .sum();
            let mut count = entries.iter().filter(|entry| owned(entry)).count();
            let mut drop = Vec::new();
            for entry in entries.iter().filter(|entry| owned(entry)) {
                if bytes <= max_bytes && count <= max_count {
                    break;
                }
                drop.push(entry.id.clone());
                bytes -= entry.bytes;
                count -= 1;
            }
            entries.retain(|entry| !drop.contains(&entry.id));
        }
        saved
    }

    fn read_at(
        &self,
        now: u64,
        bot_id: &str,
        thread_id: &str,
        id: &str,
        offset: usize,
    ) -> Option<Page> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|entry| entry.expires_at > now);
        let entry = entries.iter().find(|entry| {
            entry.id == id && entry.bot_id == bot_id && entry.thread_id == thread_id
        })?;
        if offset > entry.text.len() {
            return None;
        }
        let start = match entry.text.get(offset) {
            Some(unit) if (0xdc00..=0xdfff).contains(unit) => offset.saturating_sub(1),
            _ => offset,
        };
        let page = prefix(&entry.text[start..], PREVIEW_UNITS);
        Some(Page {
            id: entry.id.clone(),
            text: String::from_utf16_lossy(page),
            offset: start,
            next_offset: start + page.len(),
            length: entry.text.len(),
            truncated: entry.truncated,
            expires_at: entry.expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = TTL_MS;

    #[test]
    fn only_the_owning_bot_and_conversation_reads_a_result_until_it_expires() {
        let store = ToolResults::default();
        let saved = store.save_at(1_000, "b", "t", "hello", false);
        assert_eq!(saved.expires_at, 1_000 + HOUR);
        assert!(store.read_at(2_000, "b", "t", &saved.id, 0).is_some());
        assert!(store.read_at(2_000, "other", "t", &saved.id, 0).is_none());
        assert!(store.read_at(2_000, "b", "other", &saved.id, 0).is_none());
        assert!(
            store
                .read_at(1_000 + HOUR - 1, "b", "t", &saved.id, 0)
                .is_some()
        );
        assert!(
            store
                .read_at(1_000 + HOUR, "b", "t", &saved.id, 0)
                .is_none()
        );
    }

    #[test]
    fn an_owner_keeps_sixteen_results_and_two_mebibytes_and_loses_the_oldest_first() {
        let store = ToolResults::default();
        let ids: Vec<String> = (0..17)
            .map(|_| store.save_at(0, "b", "t", "x", false).id)
            .collect();
        assert!(store.read_at(1, "b", "t", &ids[0], 0).is_none());
        assert!(store.read_at(1, "b", "t", &ids[1], 0).is_some());
        let store = ToolResults::default();
        let wide = "é".repeat(MAX_UNITS);
        let ids: Vec<String> = (0..9)
            .map(|_| store.save_at(0, "b", "t", &wide, false).id)
            .collect();
        assert!(store.read_at(1, "b", "t", &ids[0], 0).is_none());
        assert!(store.read_at(1, "b", "t", &ids[8], 0).is_some());
    }

    #[test]
    fn a_page_counts_utf16_units_and_never_starts_inside_a_pair() {
        let store = ToolResults::default();
        let saved = store.save_at(0, "b", "t", "a😀b", false);
        assert_eq!(saved.length, 4);
        let page = store.read_at(0, "b", "t", &saved.id, 2).unwrap();
        assert_eq!(
            (page.offset, page.text.as_str(), page.next_offset),
            (1, "😀b", 4)
        );
        assert!(store.read_at(0, "b", "t", &saved.id, 5).is_none());
        assert!(
            store
                .read_at(0, "b", "t", &saved.id, 4)
                .unwrap()
                .text
                .is_empty()
        );
    }

    #[test]
    fn text_past_the_limit_is_cut_and_flagged() {
        let store = ToolResults::default();
        let saved = store.save_at(0, "b", "t", &"a".repeat(MAX_UNITS + 5), false);
        assert_eq!((saved.length, saved.truncated), (MAX_UNITS, true));
    }
}
