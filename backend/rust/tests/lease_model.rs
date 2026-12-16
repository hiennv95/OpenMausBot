#![cfg(unix)]
//! Random acquire / release / crash sequences over one workspace, mixing Rust and pinned Node owners.

#[path = "../src/test_model.rs"]
mod test_model;
#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

const LEASE: &str = "openmausbot-server.lease";
const SLOTS: usize = 3;
const NODE_HOLDER: &str = r#"
import { acquireDataDirLease } from './electron/data-dir-lease.mjs';
let lease;
try {
  lease = acquireDataDirLease(process.argv[1]);
} catch (error) {
  if (!/already using this data directory|already being recovered/.test(error.message)) throw error;
  console.log("busy");
  process.exit(0);
}
console.log("acquired");
process.stdin.resume();
process.stdin.once("end", () => { lease.release(); console.log("released"); });
"#;

#[derive(Clone, Copy, Debug)]
enum Op {
    Acquire {
        slot: usize,
        node: bool,
    },
    Release {
        slot: usize,
    },
    Crash {
        slot: usize,
    },
    /// Leave the records of a recovery that died after winning the reaper election.
    CrashedReaper,
}

struct Holder {
    child: Child,
    output: BufReader<std::process::ChildStdout>,
}

impl Holder {
    fn line(&mut self) -> String {
        let mut line = String::new();
        loop {
            line.clear();
            if self.output.read_line(&mut line).unwrap() == 0 {
                return "exited".into();
            }
            // The libtest harness shares stdout with the Rust worker.
            for word in ["acquired", "busy", "released"] {
                if line.trim().ends_with(word) {
                    return word.into();
                }
            }
        }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "fixture subprocess"]
fn model_lease_worker() {
    let directory = std::env::var_os("OMB_LEASE_MODEL_DIR").expect("isolated fixture");
    let lease = match WorkspaceLease::acquire(Path::new(&directory)) {
        Ok(lease) => lease,
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{error}");
            println!("busy");
            return;
        }
    };
    println!("acquired");
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    lease.ensure_current().unwrap();
    drop(lease);
    println!("released");
}

fn spawn(directory: &Path, node: bool) -> Holder {
    let mut command = if node {
        let mut command = Command::new("node");
        command
            .args(["--input-type=module", "-e", NODE_HOLDER])
            .arg(directory)
            .current_dir(test_upstream::root());
        command
    } else {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "--nocapture", "model_lease_worker"])
            .env("OMB_LEASE_MODEL_DIR", directory);
        command
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    Holder { child, output }
}

fn record(directory: &Path) -> Option<Value> {
    fs::read(directory.join(LEASE))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).expect("lease record is always complete JSON"))
}

fn run(ops: &[Op]) -> Result<(), String> {
    let workspace = tempfile::tempdir().unwrap();
    let directory = workspace.path();
    let mut holders: [Option<Holder>; SLOTS] = Default::default();
    let mut owner: Option<usize> = None;
    let mut reapers = 0u32;
    for (step, &op) in ops.iter().enumerate() {
        let fail = |what: String| Err(format!("step {step} {op:?}: {what}"));
        match op {
            Op::Acquire { slot, node } => {
                if owner == Some(slot) {
                    continue;
                }
                let mut holder = spawn(directory, node);
                let answer = holder.line();
                let expected = if owner.is_some() { "busy" } else { "acquired" };
                if answer != expected {
                    return fail(format!("expected {expected}, got {answer}"));
                }
                if answer == "acquired" {
                    owner = Some(slot);
                    holders[slot] = Some(holder);
                }
            }
            Op::Release { slot } => {
                let Some(mut holder) = holders[slot].take() else {
                    continue;
                };
                drop(holder.child.stdin.take());
                let answer = holder.line();
                if answer != "released" || !holder.child.wait().unwrap().success() {
                    return fail(format!("release answered {answer}"));
                }
                owner = None;
                if record(directory).is_some() {
                    return fail("a released lease left its record".into());
                }
            }
            Op::Crash { slot } => {
                if holders[slot].take().is_some() {
                    owner = None;
                }
            }
            Op::CrashedReaper => {
                // Only meaningful while a stale record waits for recovery, and once per record.
                let (None, Some(stale)) = (owner, record(directory)) else {
                    continue;
                };
                let token = stale["token"].as_str().unwrap();
                let name = directory.join(format!("{LEASE}.reap-{token}"));
                if name.exists() {
                    continue;
                }
                let mut reaper = stale.clone();
                reapers += 1;
                reaper["token"] = json!(format!("00000000-0000-4000-8000-{reapers:012}"));
                reaper["targetToken"] = json!(token);
                let mut file = fs::File::create(name).unwrap();
                writeln!(file, "{reaper}").unwrap();
            }
        }
        if let Some(slot) = owner {
            let pid = holders[slot].as_ref().unwrap().child.id();
            match record(directory) {
                Some(row) if row["pid"] == pid => {}
                other => return fail(format!("owner {pid} but the record is {other:?}")),
            }
        }
        // A probe from this process must agree with the model.
        if owner.is_some() && WorkspaceLease::acquire(directory).is_ok() {
            return fail("a second owner was admitted".into());
        }
    }
    Ok(())
}

#[test]
fn random_owner_sequences_keep_one_holder_and_stay_recoverable() {
    test_model::check(
        test_model::sequences(12),
        14,
        |rng| match rng.below(8) {
            0..=3 => Op::Acquire {
                slot: rng.below(SLOTS),
                node: rng.below(2) == 0,
            },
            4 => Op::Release {
                slot: rng.below(SLOTS),
            },
            5 | 6 => Op::Crash {
                slot: rng.below(SLOTS),
            },
            _ => Op::CrashedReaper,
        },
        run,
    );
}
