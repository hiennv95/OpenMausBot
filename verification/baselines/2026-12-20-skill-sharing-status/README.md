# Standalone skill sharing setting

A pinned Node fixture and the regular Rust backend compare the owner `GET /api/config` projection of the skill sharing mode. The mode is off when the shared library is disabled, uses the configured mode when enabled, and falls back to ask when the stored setting is missing or invalid. The fixture uses a fake Claude CLI and token with dispatch off.

`red.log` records the missing field on the previous debug build. `green.log` records the four matching cases. The mutant removes the library requirement and is caught when a saved automatic mode exists while the library is off.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='standalone skill sharing config' verification/startup-catalog-replay.test.mjs
```

The comparison covers the saved mode as shown in Settings. Live skill sharing and full startup replay are still open.
