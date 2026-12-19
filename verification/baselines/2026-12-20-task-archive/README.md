# Archive and snooze on the default backend

Pinned Node accepts a JSON numeric `-0` in archive and snooze timestamps, and serializes it as `0`. Rust previously retained its sign. Both fields share the same validation and now canonicalize zero before updating wire and persistent state. No route expansion is required.

- `before.log` gives the ordinary archive and restore control, green on both formats before the change.
- `red.log` shows four release baseline failures with raw numeric `-0`. The bot and task carry signed zero on Rust and zero on Node.
- `debug-green.log` covers both default formats and the unchanged original archive contract case. The checks compare archive and restore bodies, main-thread repicking, failed-save atomicity, elapsed snoozes, SSE, stored snooze state, explicit clearing, Rust restart and Node reopen.
- `mutant-zero.diff` removes the canonicalization. Its binary fails the same exact wire comparisons on both formats.

Format 2 uses `OMB_CLAUDE_DISPATCH=1` to mount the existing writable route, but sends no turns. Format 3 uses the default without that switch. Fixtures use isolated workspaces and owner tokens. Waking a snoozed conversation on unread activity remains verified by the separate contract fixture.

Reproduce with Node 26 and a default binary:

```sh
OMB_RUST_ARCHIVE_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default archive and restore|default snooze expiration' \
  backend/rust/tests/differential/task-writes.test.mjs
```

The isolated default release passes all four differential cases.
The integrated source passes all-targets Clippy, Rust formatting, and
repository lint. See release-green.log and combined-*.log.
