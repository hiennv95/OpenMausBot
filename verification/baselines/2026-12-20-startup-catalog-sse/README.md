# Startup provider catalog replay gap

A Node-created format 3 workspace and its Node comparison copy both start with
a stale Claude model catalog. The test uses only the pinned Node server's fake
Claude fixture, a sealed executable search path, temporary directories and a
generated fake owner token. It leaves dispatch off and performs no edits, so
the SSE comparison records startup rather than mutation events.

The default release at 70c50ba1 leaves the fixture default model in its cache
and replays zero frames after sequence 0. Pinned Node replaces that model with
`claude-sonnet-5-5` and replays `config` frames with sequences 1 through 9.
The first wire difference is the absent config frame at sequence 1.

Pinned Node attaches a config publisher to each pending
`startupModelRefresh` in `server/index.ts`. Its separate `readAtStart`
path publishes when a seeded engine status changes. Rust's
`workspace/provider_startup.rs` publishes following a successful official
Codex catalog refresh. It does not refresh the configured Claude catalog during
startup. Restoring this slice requires the actual catalog refresh and its
completion event, plus the other provider refresh publishers for the complete
startup trace. This fixture makes no production change or green claim.

Reproduce with Node 26 and the default release binary. This command is expected
to fail until the startup catalog gap is ported.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  verification/startup-catalog-replay.test.mjs
```

`red.log` and `red-repeat.log` retain the comparison. The future green test
also compares the full persisted catalogs, omitting only cache build metadata
and timestamps.
