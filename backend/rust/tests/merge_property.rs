#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::cloud_send::merge::{Held, merge_thread};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import { mergeThread } from './server/cloud-chat-merge.ts';
import { readFileSync } from 'node:fs';
const cases = JSON.parse(readFileSync(0, 'utf8'));
process.stdout.write(JSON.stringify(cases.map(({ sent, held }) => {
  const merged = mergeThread(sent, held, { keepSummaries: true });
  return { added: merged.added, relinked: merged.relinked.map((link) => [link.id, link.parentId]), leaf: merged.leaf };
})));
"#;

struct Random(u64);

impl Random {
    fn below(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % most
    }
}

fn row(id: usize, at: u64, role: &str, parent: Option<usize>) -> Value {
    let mut row = json!({"id": format!("r{id}"), "at": at, "role": role, "kind": "text"});
    if let Some(parent) = parent {
        row["parentId"] = json!(format!("r{parent}"));
    }
    row
}

fn pick(random: &mut Random, rows: &[Value]) -> (Vec<Value>, Value) {
    let mut kept: Vec<Value> = rows
        .iter()
        .filter(|_| random.below(10) < 7)
        .cloned()
        .collect();
    for one in &mut kept {
        if random.below(8) == 0 {
            one.as_object_mut().unwrap().remove("parentId");
        }
    }
    let leaf = match kept.len() {
        0 => Value::Null,
        count if random.below(6) == 0 => {
            let _ = count;
            Value::Null
        }
        count => kept[random.below(count as u64) as usize]["id"].clone(),
    };
    (kept, leaf)
}

fn thread(rows: Vec<Value>, leaf: Value) -> Value {
    json!({"rows": rows, "leaf": leaf})
}

fn cases(count: usize) -> Vec<(Value, Value)> {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    (0..count)
        .map(|_| {
            let size = 1 + random.below(14) as usize;
            let pool: Vec<Value> = (0..size)
                .map(|id| {
                    let parent = (id > 0 && random.below(7) != 0).then(|| {
                        if random.below(3) == 0 {
                            random.below(id as u64) as usize
                        } else {
                            id - 1
                        }
                    });
                    let role = if random.below(2) == 0 { "user" } else { "bot" };
                    row(id, random.below(12), role, parent)
                })
                .collect();
            let (sent, sent_leaf) = pick(&mut random, &pool);
            let (held, held_leaf) = pick(&mut random, &pool);
            (thread(sent, sent_leaf), thread(held, held_leaf))
        })
        .collect()
}

fn held(rows: &Value) -> Vec<Held> {
    rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| Held {
            id: row["id"].as_str().unwrap().to_owned(),
            at: row["at"].as_f64().unwrap(),
            role: row["role"].as_str().unwrap().to_owned(),
            parent: row["parentId"].as_str().map(str::to_owned),
        })
        .collect()
}

#[test]
fn merging_generated_threads_matches_pinned_node() {
    let cases = cases(3_000);
    let input: Vec<Value> = cases
        .iter()
        .map(|(sent, held)| json!({"sent": sent, "held": held}))
        .collect();
    let mut child = Command::new("node")
        .args(["--input-type=module", "-e", ORACLE])
        .current_dir(test_upstream::root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let text = serde_json::to_vec(&input).unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&text));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let (mut moved, mut relinks) = (0, 0);
    for ((sent, there), node) in cases.iter().zip(expected) {
        let merged = merge_thread(
            sent["rows"].as_array().unwrap(),
            sent["leaf"].as_str(),
            &held(there),
            there["leaf"].as_str(),
        );
        let rust = json!({
            "added": merged.added,
            "relinked": merged.relinked.iter().map(|(id, parent)| json!([id, parent])).collect::<Vec<_>>(),
            "leaf": merged.leaf,
        });
        assert_eq!(rust, node, "sent {sent}\nheld {there}");
        relinks += usize::from(!merged.relinked.is_empty());
        moved += usize::from(!merged.relinked.is_empty() || !merged.added.is_empty());
    }
    assert!(moved > 500, "{moved} of the generated threads add rows");
    assert!(
        relinks > 100,
        "{relinks} of the generated threads relink rows"
    );
}
