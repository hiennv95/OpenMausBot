#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use omb_backend::events::{ReplayBuffer, ReplayFrame};

#[derive(Arbitrary, Debug)]
struct Frame {
    seq: u64,
    kind: u8,
    json: Option<String>,
    client_json: Option<String>,
    same_client: bool,
    payload: bool,
}

#[derive(Arbitrary, Debug)]
struct Input {
    max_frames: u8,
    max_chars: u16,
    frames: Vec<Frame>,
    resumes: Vec<(u64, u64)>,
}

fn retained(frame: &ReplayFrame) -> usize {
    let units = |text: &Option<String>| {
        text.as_deref()
            .map_or(0, |text| text.encode_utf16().count())
    };
    let json = units(&frame.json);
    let client = if frame.client_json == frame.json {
        0
    } else {
        units(&frame.client_json)
    };
    json + client + if frame.payload.is_some() { json } else { 0 }
}

fuzz_target!(|input: Input| {
    let max_frames = usize::from(input.max_frames);
    let max_chars = usize::from(input.max_chars);
    let mut buffer = ReplayBuffer::with_limits(max_frames, max_chars);
    let mut pushed = Vec::new();
    for frame in input.frames.into_iter().take(512) {
        let kind = ["screen", "power", "message", "bot"][usize::from(frame.kind % 4)];
        let client_json = if frame.same_client {
            frame.json.clone()
        } else {
            frame.client_json
        };
        let payload = frame.payload.then(serde_json::Map::new);
        buffer.push(ReplayFrame {
            seq: frame.seq,
            kind: kind.to_owned(),
            json: frame.json,
            client_json,
            payload,
            person: None,
            frames: None,
        });
        pushed.push(frame.seq);

        let held: Vec<_> = buffer.iter().collect();
        assert!(!held.is_empty());
        if held.len() > 1 {
            assert!(held.len() <= max_frames);
            assert!(held.iter().map(|frame| retained(frame)).sum::<usize>() <= max_chars);
        }
        let seqs: Vec<u64> = held.iter().map(|frame| frame.seq).collect();
        assert!(
            pushed.ends_with(&seqs),
            "the buffer keeps the newest frames in order"
        );
        for frame in &held {
            if matches!(frame.kind.as_str(), "screen" | "power") {
                assert!(
                    frame.json.is_none() && frame.client_json.is_none() && frame.payload.is_none()
                );
            }
        }
    }
    for (since, last) in input.resumes.into_iter().take(64) {
        let _ = buffer.can_resume_from(since, last);
    }
});
