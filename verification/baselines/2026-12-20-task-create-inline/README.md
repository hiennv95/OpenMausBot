# Format 2 desktop unselected Ask task creation

The regular backend creates or retries a task under the workspace lease with
Claude dispatch off. The differential compares pinned Node's response and bot
event, the complete JSON roster with new IDs and timestamps normalized, and
the task's ordered field names in the SQLite shadow. The existing task
metadata route still needs opt-in dispatch on format 2, so the fixture
restarts with it enabled to rename the task. It restarts with dispatch off
again for the creation retry and then reopens the workspace in Node.

- `red.log` records format 3 passing and format 2 returning a 404 for the
  missing task creation route.
- `shadow-fixture.log` records the initial immediate read before Node's
  asynchronous shadow update completed.
- `debug-green.log` records both formats passing. A separate Rust-side
  assertion reads the shadow immediately.
- `mutant.log` records removing the inline creation-key check. The fixture
  catches the duplicate 201 for a task already created by Node.
- `allowlist-red.log` records the old format 2 route response. In
  `allowlist-green.log` both formats return the exact malformed-request
  response and leave each workspace unchanged.

Run with Node 26 and select the regular Rust binary.

```sh
OMB_RUST_TASK_CREATE_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default unselected Ask' \
  backend/rust/tests/differential/task-writes.test.mjs
```
