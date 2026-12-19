# Conversation link parity

The isolated differential uses the pinned Node fake Claude CLI and the regular
Rust binary with opt-in Claude dispatch. Both format 2 and format 3 fixtures
check successful GitHub and GitLab replies, the bot event, the saved task,
unrelated edits, manual changes, clearing, validation, Rust restart, and Node
reopening the Rust directory.

- `red.log` records the two failures on the pre-fix release binary. Both
  Rust snapshots omit the first suggested link.
- `cached-projection-red.log` records the follow-up red with automatic
  suggestions enabled. Renaming a format 3 task drops the suggestion from the
  response because the in-memory projection holds the old task record.
- `debug-green.log` records both tests passing with persisted suggestions
  reflected in the format 3 projection.
- `mutant.log` records both tests catching a settlement guard that matches
  `LiveOutcome::Stopped` in place of `LiveOutcome::Answered(_)`.
- `contract-green.log` records the existing contract-fixture differential
  passing. `contract-check.log` records its Rust compile check.
- `setup-deps.log` records a fixture dependency setup failure before either
  backend comparison ran.

Run with Node 26 and select the regular Rust binary.

```sh
OMB_RUST_LINK_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default conversation links' \
  backend/rust/tests/differential/task-writes.test.mjs
```
