"""Apply one defect at a time to the Rust sources and show which test kills it.

Run from the repository root with OMB_VERIFY_UPSTREAM_SOURCE set. Sources are restored after each.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path("backend/rust")
LEASE = "cargo test --locked --test lease_model"
MODEL = "cargo test --locked --features contract-fixture --bin omb-backend model_tests"
DIFF = ("CARGO_PROFILE_RELEASE_STRIP=false cargo build --release --locked --features contract-fixture"
        " --target-dir target/contract-fixture && node --test --test-concurrency=1 --test-force-exit"
        " --test-name-pattern='idle Stop' tests/differential/state-sequences.test.mjs")
SHUTDOWN = ("cargo build --locked --features contract-fixture && OMB_RUST_CONTRACT_BIN=$PWD/target/debug/omb-backend"
            " node --test --test-concurrency=1 --test-force-exit --test-name-pattern='cut off by shutdown'"
            " tests/differential/state-sequences.test.mjs")
BYTES = ("cargo build --locked && OMB_RUST_DISPATCH_BIN=$PWD/target/debug/omb-backend node --test --test-force-exit"
         " --test-concurrency=1 --test-name-pattern='marking a conversation read' tests/differential/bots-json-bytes.test.mjs")
RECOVERY = ("cargo build --locked && OMB_RUST_BIN=$PWD/target/debug/omb-backend node --test --test-force-exit"
            " --test-concurrency=1 tests/differential/registry-recovery.test.mjs")
HISTORY = "src/workspace/history.rs"

DEFECTS = [
    ("lease: retire an owner without proving it dead", "src/workspace_lease.rs",
     [("    stale.prove_dead(local)?;\n    claim_reaper", "    claim_reaper"),
      ("        stale.prove_dead(local)?;\n        match unlinkat", "        match unlinkat")], LEASE),
    ("C1: failure row hangs off the request, not the newest row", HISTORY,
     [('''            let parent = active_leaf(tx, thread)?
                .ok_or_else(|| io::Error::other("missing live turn leaf"))?;
            let id''', '''            let parent = terminal
                .as_ref()
                .and_then(|row| row["id"].as_str())
                .unwrap_or(user_id);
            let id''')], MODEL),
    ("C2: Stop recovery ignores permission cards", "src/workspace/history/stop.rs",
     [("OR kind = 'options' AND json_extract(json, '$.card.requestType') = 'permission'", "OR 0")], MODEL),
    ("C3: the reply behind a card is not marked terminal", HISTORY,
     [("Ok((user, before.filter(|row| is_reply_of(row, turn))))", "Ok((user, before.filter(|_| false)))"),
      ("is_reply_of(&before, turn).then_some(before)",
       'is_reply_of(&before, turn).then_some(before).filter(|row| row["id"] == leaf.as_str())')], MODEL),
    ("activity: a verdict chip is not stepped over", HISTORY,
     [('row["kind"] == "options" || row["kind"] == "activity" || row["steered"] == true',
       'row["kind"] == "options" || row["steered"] == true')], MODEL),
    ("activity: Stop recovery ignores a verdict chip", "src/workspace/history/stop.rs",
     [("OR kind = 'activity'", "OR 0")], MODEL),
    ("O1: a steered newest row cannot settle", HISTORY,
     [('row["steered"] != true && !owned(&row)', "!owned(&row)")], MODEL),
    ("O1: settle through any steer without checking it leads back", HISTORY,
     [('.filter(|row| row["id"] == user_id || owned(row))', "")], MODEL),
    ("turn: an answered request stays pending", HISTORY,
     [('user["requestPending"] = json!(false);\n            None', "None")], MODEL),
    ("queue: restart recovery writes a row that already exists", "src/workspace/history/queue.rs",
     [("if !has_request {", "if has_request || !has_request {")], MODEL),
    ("O4: shutdown does not wait for a running turn to settle", "src/main.rs",
     [("if tokio::time::timeout(SHUTDOWN_DEADLINE, workspace::drain_turns()).await.is_err() {",
       "if tokio::time::timeout(SHUTDOWN_DEADLINE, async {}).await.is_err() {")], SHUTDOWN),
    ("recovery: a half-renamed Node save is accepted", "src/registry/write/bots/node_undo.rs",
     [("if renamed.iter().all(|done| *done) {", "if renamed.iter().any(|done| *done) {")], RECOVERY),
    ("order: a task edit leaves the bot's unread flag stale", "src/registry/write/inline.rs",
     [('    replacement["unread"] = json!(', "    let _unused = json!(")], BYTES),
    ("O3: an idle Stop cancels nothing", "src/workspace/claude_dispatch.rs",
     [("if let Some(request_id) = latest {", "if let Some(request_id) = latest.filter(|_| false) {")], DIFF),
]

missed = []
for name, path, edits, command in DEFECTS:
    file = ROOT / path
    source = file.read_text()
    mutated = source
    for old, new in edits:
        assert mutated.count(old) == 1, (name, old, mutated.count(old))
        mutated = mutated.replace(old, new)
    file.write_text(mutated)
    try:
        run = subprocess.run(command, shell=True, cwd=ROOT, capture_output=True, text=True)
    finally:
        file.write_text(source)
    output = run.stdout + run.stderr
    killers = re.findall(r"^test (\S+) \.\.\. FAILED|^\s*✖ (.+?) \(\d", output, re.M)
    killers = sorted({cargo or node for cargo, node in killers} - {"failing tests:"})
    print(f"== {name}\n$ {command}\nexit {run.returncode}; killed by: {', '.join(killers) or 'NOTHING'}")
    for failure in re.findall(r"^(seed \d+: .*|.*left: .*|.*right: .*)$", output, re.M):
        print("  ", failure)
    if not killers:
        missed.append(name)
        print(output[-3000:])
    sys.stdout.flush()
print(f"{len(DEFECTS) - len(missed)}/{len(DEFECTS)} defects killed")
sys.exit(bool(missed))
