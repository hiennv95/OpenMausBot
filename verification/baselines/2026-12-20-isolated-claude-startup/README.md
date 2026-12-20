# Isolated Claude startup replay

The fixture saves its fake Claude instance under `fixture-Claude` so pinned Node does not add its product fleet. It starts two copies of the same Node-created workspace. The current-build cache starts with a fresh timestamp and the stale cache starts with an earlier build. On the stale copy both backends replace the cached list, then the differential compares replay from cursor zero.

Pinned Node emits one config frame for the stale cache and none for the fresh cache. Rust emits none in either case. This isolates the Claude refresh from the original nine-frame fixture and remains red until the full standalone config payload can be published safely.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='a stale isolated Claude' verification/startup-catalog-replay.test.mjs
```
