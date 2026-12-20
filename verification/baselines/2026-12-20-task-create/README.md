# Desktop unselected Ask task creation

The differential seeds an isolated settled format 3 directory with pinned Node
and runs the regular Rust binary with dispatch off. It compares authorization,
send IDs, concurrent creation and retry, the bot SSE event and persisted task
row. It renames the new task before restart and reopens the same directory with
Rust and Node.

- `red-status.log` records the missing production route returning 404 where
  Node returns its desktop authorization error. `red.log` records the initial
  run that surfaced the empty Rust response as a JSON parse error.
- `projection-red.log` records a same-process rename losing Node's idle task
  fields after the route was mounted.
- `debug-green.log` records the full differential passing.
- `mutant.log` records a disabled task-cache update caught on same-process
  rename after creation succeeded.
- `contract-green.log` records the existing task differential passing,
  including the injected SQLite rollback. `contract-check.log` records the
  fixture build check.

Run with Node 26 and select the regular Rust binary.

```sh
OMB_RUST_TASK_CREATE_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default unselected Ask' \
  backend/rust/tests/differential/task-writes.test.mjs
```
