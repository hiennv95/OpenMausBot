# Standalone startup feature status

The isolated pinned Node fixture and regular Rust backend exercise `GET /api/config` with a fake Claude CLI, temporary workspace and generated owner token. The four cases cover defaults, explicit feature values and two invalid review limits. Node reports the fallback of 10 when its persisted config parser rejects an out-of-range integer.

- `red.log` records four failures against the previous regular release because Rust omitted the tested fields.
- `green.log` records the four passing comparisons on the patched regular debug build.
- `mutant-auto-recall.log` records the effect of changing auto recall to require an explicit opt-in. The configured case still passes and all three default cases catch the regression.
- `fixture-calibration.log` retains the first oracle run, which established that Node validates saved review limits before projecting them.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='standalone feature config' verification/startup-catalog-replay.test.mjs
```

This evidence covers the config read. The runtime projection and complete startup SSE replay remain open in the deviation registry.
