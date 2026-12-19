# Workspace storage: Node pending-save recovery

Base `45d68bf0`. Imported the existing recovery implementation and its unchanged
13-case differential from `8d2c8f62` after reviewing that commit and `a301c33b`.
All mutations use throwaway, Node-seeded folders. No real CLI/service/token or
user application directory is involved. Dispatch remains opt-in and these
startup tests do not enable it.

```sh
OMB_RUST_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  backend/rust/tests/differential/registry-recovery.test.mjs
```

`red.log`: captured root default release before recovery; 8 failures and 5
passing controls. The error is `workspace has pending registry recovery`.
`setup-missing-dependency.log` records an earlier fixture setup failure;
linking the primary workspace's installed node_modules fixed it.
`build-debug.log` and `green-debug.log`: 13/13 pass on the restored implementation, default
features, no contract-fixture code. A combined default-release rerun is still
required before calling this production-verified.

`mutant-half-renamed.{diff,log}` changes accepting a fully renamed save to
accepting a save when any file was renamed. The between-two-renames
differential catches the behavior change. The original source is restored.

This advances the workspace-storage group but does not mark the whole group
passed: format-2 writes still do not refresh Node's registry.db mirror, the
full set of startup formats/migrations is not covered, and disk/I/O failure
boundaries beyond the exercised cut points need separate qualification.
These are code or verification gaps, not external-service blockers.
