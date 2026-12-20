# Selected Ask task creation

The regular binary accepts explicit `select:true, approvalMode:"ask"` with
dispatch off. The pinned Node comparison covers owner authorization, invalid
and duplicate send IDs, a concurrent retry, the response and live bot event,
the new active conversation's empty history, the independent main thread,
the format-specific roster and task row, and retries after switching away,
restarting, and reopening the directory in Node.

- `red.log` and `selected-red.log` record the previous release's rejection on
  both layouts. Node validates the send ID and accepts valid creation.
- `green.log` checks selected and unselected creation on the debug binary.
- `recovery-green.log` checks format 3 after a process exits at the row commit
  and after roster publication. Both Rust and Node recover the transaction.
- `mutant.diff` and `mutant.log` record passing unselected persistence to the
  writer while still selecting the new conversation in memory. The
  differential catches the old active thread left on disk.
- `debug-selected.log` records the first format 3 roster check before matching
  Node's placement of resume cursors on the row only.

Use Node 26 and point the fixture to the regular binary.

```sh
OMB_RUST_TASK_CREATE_BIN="$PWD/backend/rust/target/debug/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default (selected|unselected) Ask' \
  backend/rust/tests/differential/task-writes.test.mjs
node verification/with-upstream.mjs cargo test --manifest-path backend/rust/Cargo.toml \
  --lib either_reader_recovers_selected_ask_task_and_roster_together
```
