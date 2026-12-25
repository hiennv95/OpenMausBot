//! What each conversation sent its model, so the next request starts with all of it and a prompt cache can reuse it.
//! Pinned Node: `openai-chat-replay.ts`. Held in memory only.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_THREADS: usize = 256;
const MAX_TURN_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Said {
    /// `user` or `assistant`.
    pub role: &'static str,
    pub text: String,
}

#[derive(Clone)]
struct Kept {
    model: String,
    messages: Vec<Value>,
    /// Responses API output items, by index into `messages`.
    outputs: Outputs,
    replies: Vec<String>,
    bytes: usize,
}

#[derive(Clone)]
pub(super) struct Record {
    id: u64,
    text: String,
    sent: String,
    after: Option<[u8; 32]>,
    turn: Option<Kept>,
}

pub(super) type Outputs = BTreeMap<usize, Vec<Value>>;

#[derive(Default)]
pub(super) struct Replay {
    /// Least recently used first.
    threads: Vec<(String, Vec<Record>)>,
    next: u64,
}

fn fingerprint(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

impl Replay {
    pub fn forget(&mut self, threads: &[String]) {
        self.threads.retain(|(name, _)| {
            let thread = name.split('\u{0}').next().unwrap_or_default();
            !threads.iter().any(|gone| gone == thread)
        });
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.threads.len()
    }

    /// The transcript as it was really sent, and the id to keep this turn under.
    pub fn replay(
        &mut self,
        conversation: &str,
        transcript: &[Said],
        model: &str,
        text: &str,
    ) -> (Vec<Value>, Outputs, u64) {
        let position = self
            .threads
            .iter()
            .position(|(name, _)| name == conversation);
        let records = position.map_or_else(Vec::new, |at| self.threads.remove(at).1);
        let mut found: Vec<(usize, Record)> = Vec::new();
        let mut next = records.len();
        for (index, said) in transcript.iter().enumerate().rev() {
            if next == 0 {
                break;
            }
            if said.role != "user" || said.text.is_empty() {
                continue;
            }
            let after = index
                .checked_sub(1)
                .map(|before| fingerprint(&transcript[before].text));
            let tail = format!("\n\n{}", said.text);
            if let Some(at) = (0..next).rev().find(|at| {
                let record = &records[*at];
                (record.text == said.text || record.text.ends_with(&tail))
                    && after.is_none_or(|after| record.after == Some(after))
            }) {
                found.push((index, records[at].clone()));
                next = at;
            }
        }
        found.reverse();
        let mut history = Vec::new();
        let mut outputs = Outputs::new();
        let mut index = 0;
        while index < transcript.len() {
            let said = &transcript[index];
            let record = found.iter().find(|(at, _)| *at == index).map(|(_, r)| r);
            history.push(json!({"role": said.role,
                "content": record.map_or(&said.text, |record| &record.sent)}));
            if let Some(turn) = record
                .and_then(|record| record.turn.as_ref())
                .filter(|turn| turn.model == model)
            {
                let end = (index + 1 + turn.replies.len()).min(transcript.len());
                let stored = &transcript[index + 1..end];
                if stored.len() == turn.replies.len()
                    && stored.iter().zip(&turn.replies).all(|(said, reply)| {
                        said.role == "assistant" && said.text.trim() == reply.trim()
                    })
                {
                    let base = history.len();
                    outputs.extend(
                        turn.outputs
                            .iter()
                            .map(|(at, items)| (base + at, items.clone())),
                    );
                    history.extend(turn.messages.iter().cloned());
                    index += stored.len();
                }
            }
            index += 1;
        }
        self.next += 1;
        let mut kept: Vec<Record> = found.into_iter().map(|(_, record)| record).collect();
        kept.push(Record {
            id: self.next,
            text: text.to_owned(),
            sent: text.to_owned(),
            after: transcript.last().map(|said| fingerprint(&said.text)),
            turn: None,
        });
        self.threads.push((conversation.to_owned(), kept));
        if self.threads.len() > MAX_THREADS {
            self.threads.remove(0);
        }
        (history, outputs, self.next)
    }

    /// Keeps what a finished turn sent after its message, through the final reply.
    pub fn keep(
        &mut self,
        id: u64,
        model: &str,
        messages: Vec<Value>,
        outputs: Outputs,
        replies: Vec<String>,
    ) {
        let bytes = json!(messages).to_string().len()
            + outputs
                .values()
                .map(|items| json!(items).to_string().len())
                .sum::<usize>();
        let turn = Kept {
            model: model.to_owned(),
            messages,
            outputs,
            replies,
            bytes,
        };
        let records = self.threads.iter_mut().flat_map(|(_, records)| records);
        for record in records {
            if record.id == id {
                record.turn = Some(turn);
                break;
            }
        }
        let mut total: usize = self
            .threads
            .iter()
            .flat_map(|(_, records)| records)
            .filter_map(|record| record.turn.as_ref().map(|turn| turn.bytes))
            .sum();
        for (_, records) in &mut self.threads {
            if total <= MAX_TURN_BYTES {
                break;
            }
            for record in records {
                total -= record.turn.take().map_or(0, |turn| turn.bytes);
            }
        }
    }
}
