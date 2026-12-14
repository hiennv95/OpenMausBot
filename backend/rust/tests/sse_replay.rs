#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::events::{ReplayBuffer, ReplayFrame};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import { readFileSync } from 'node:fs';
import { ReplayBuffer } from './server/host/sse-replay.ts';

const results = JSON.parse(readFileSync(0, 'utf8')).map(({ maxFrames, maxChars, frames }) => {
  const buffer = new ReplayBuffer(maxFrames, maxChars);
  return [null, ...frames].map(frame => {
    if (frame) buffer.push(frame);
    const last = frame?.seq ?? 0;
    return {
      frames: [...buffer],
      resumes: Array.from({ length: last + 2 }, (_, since) => since <= last && buffer.covers(since, last)),
    };
  });
});
process.stdout.write(JSON.stringify(results));
"#;

fn frame(seq: u64, kind: &str, json_text: &str, client_json: Option<&str>) -> Value {
    json!({
        "seq": seq, "kind": kind, "json": json_text, "clientJson": client_json,
        "payload": { "kind": kind, "emoji": "🧪" }, "person": "alice", "frames": "thread",
    })
}

#[test]
fn every_replay_prefix_matches_the_typescript_backend() {
    let mut cases = Vec::new();
    let kinds = ["message", "screen", "power", "bot"];
    for first in kinds {
        for second in kinds {
            for third in kinds {
                for (max_frames, max_chars) in [(1, 64), (2, 16), (3, 20), (500, 0), (500, 21)] {
                    cases.push(json!({
                        "maxFrames": max_frames, "maxChars": max_chars,
                        "frames": [
                            frame(1, first, "é🧪", Some("é🧪")),
                            frame(2, second, "admin🧪", Some("client")),
                            frame(3, third, "é🧪", None),
                        ],
                    }));
                }
            }
        }
    }
    cases.push(json!({
        "frames": [
            { "seq": 1, "kind": "message", "json": "{}", "clientJson": null, "payload": {} },
            { "seq": 2, "kind": "message", "json": null, "clientJson": "{}", "payload": null },
            { "seq": 3, "kind": "power", "json": "{}", "clientJson": "{}", "payload": {} },
        ],
    }));

    let mut oracle = Command::new("node")
        .args([
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            ORACLE,
        ])
        .current_dir(test_upstream::root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run the TypeScript oracle with Node 24 or newer");
    oracle
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&cases).unwrap())
        .unwrap();
    let output = oracle.wait_with_output().unwrap();
    assert!(output.status.success(), "TypeScript replay oracle failed");
    let expected: Vec<Vec<Value>> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(expected.len(), cases.len());

    for (case, expected) in cases.iter().zip(expected) {
        let mut buffer = match (case["maxFrames"].as_u64(), case["maxChars"].as_u64()) {
            (Some(frames), Some(chars)) => {
                ReplayBuffer::with_limits(frames as usize, chars as usize)
            }
            _ => ReplayBuffer::default(),
        };
        let frames = case["frames"].as_array().unwrap();
        assert_eq!(expected.len(), frames.len() + 1);
        for (index, frame) in std::iter::once(None)
            .chain(frames.iter().map(Some))
            .enumerate()
        {
            let last = frame.map_or(0, |value| value["seq"].as_u64().unwrap());
            if let Some(frame) = frame {
                buffer.push(serde_json::from_value::<ReplayFrame>(frame.clone()).unwrap());
            }
            let observed = json!({
                "frames": buffer.iter().collect::<Vec<_>>(),
                "resumes": (0..=last + 1).map(|since| buffer.can_resume_from(since, last)).collect::<Vec<_>>(),
            });
            assert_eq!(observed, expected[index], "frame prefix {index} in {case}");
        }
    }
}
