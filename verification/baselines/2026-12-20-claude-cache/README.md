# Claude startup cache

An isolated format 3 workspace created by pinned Node starts with a stale
Claude model catalog. The default Rust backend refreshes the cache from the
bundled manifest. Its persisted model IDs, labels, context windows, variants,
default, and CLI-version requirements match pinned Node. The comparison ignores
only the cache build stamp and timestamp. Both backends use the repository's
fake Claude fixture in temporary homes. Rust's probe runs only `--version`.
Claude dispatch stays off.

Run the scoped comparison with Node 26 and an absolute backend executable path.

```sh
OMB_RUST_STARTUP_SSE_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern="refreshes the bundled Claude" verification/startup-catalog-replay.test.mjs
```

- `red.log` records the old default release retaining the stale catalog.
- `green.log` records the updated debug backend matching pinned Node.
- `mutant-version-gate.patch` reverses the installed CLI version comparison.
  `mutant-version-gate.log` records the resulting model catalog mismatch.
- `full-replay-red.log` records the complete startup SSE comparison. Node
  replays nine config events and Rust replays zero. The full config projection
  and other startup publishers are still required.

This slice covers stale bundled caches for configured local Claude instances.
Downloaded manifests, local discovery, custom settings, and account-specific
catalog refreshes remain open.
