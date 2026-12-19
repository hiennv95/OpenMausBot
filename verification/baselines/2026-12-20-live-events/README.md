# Production profile reconnect and replay

The test uses an isolated Node-created workspace and the default Rust binary
with Claude dispatch off. Each server receives two real profile writes. The
first lands between snapshot and reconnect. The second lands while the stream
is open. The test checks the resumed hello, SSE wire ID, retained and live bot
frames in order, snapshot progress, and valid, stale and foreign cursor handling.

Pinned Node publishes one bot frame from the stored profile change and another
from the HTTP handler. Before the fix, Rust published one per write. The red
comparison preserves both frames and checks their order on the wire.

- `red.log` shows the missing second frame in replay and live delivery.
- `debug-green.log` and `debug-green-both.log` exercise the fixed default
  binary, including formats 2 and 3.
- `mutant-single-publication.diff` and `mutant-single-publication.log`
  capture the single-publication behavior mutant.
- `setup-*.log` records fixture-only corrections for dependency setup,
  a missing seed file, a fixture key and the environment identity.

Use Node 26 with the default release binary:

```sh
OMB_RUST_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='default backend reconnects' \
  backend/rust/tests/differential/snapshot-resume.test.mjs
```

The original synthetic replay retention, heartbeat and backpressure assertions
remain intact. Startup engine-catalog producers and original-app reconnect
acceptance remain open. This fixture compares public profile events from a
snapshot cursor, after startup.
