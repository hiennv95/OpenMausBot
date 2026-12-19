# Existing format-2 shadow mirror refresh

The red rename/pin differential reads registry.db directly after Rust stops,
before Node can open or repair it: identity.bots is stale. The seed now waits
for pinned Node's five-second delayed shadow backfill, so it actually contains
a completed v2/layout=json mirror. `setup-no-backfill.log` retains the earlier
fixture setup failure.

The common inline writer now refreshes that disposable mirror only after the
JSON file is successfully persisted and synced. It keeps existing seq values,
uses Node's owner/file identity construction and exact serialized task records,
and commits rows and identity together. A failure leaves JSON authoritative,
keeps the old identity/rows through transaction rollback, and retries at the
next successful JSON write. Connections use Node's 100ms busy timeout and shadow
sync/checkpoint pragmas. An absent or non-v2/non-json database is left alone.
OMB_THREAD_ROWS=off is respected; the test compares all rows and metadata before
and after a real title change against pinned Node.

```sh
OMB_RUST_DISPATCH_BIN=/absolute/path/to/omb-backend \
  node verification/with-upstream.mjs node --test \
  backend/rust/tests/differential/bots-json-bytes.test.mjs
CARGO_BUILD_JOBS=4 cargo test --manifest-path backend/rust/Cargo.toml \
  --lib registry::write::inline::mirror
```

Evidence:

- `red.log`: stale mirror identity after rename/pin on captured default release.
- `green-debug.log`: original six byte comparisons plus direct mirror checks.
- `green-restart-debug-2.log`: six pass with exact Node-vs-Rust seq/record
  comparisons, Rust restart and Node reopen. The mirror is checked before Node
  can repair it. No original assertion was removed or weakened.
- `off-red.log`, `off-green.log`: Node keeps an explicitly disabled shadow
  untouched; Rust initially refreshed it, then matches after the fix.
- `unit-green.log`: unsupported schemas remain byte-identical; injected shadow
  write failure rolls back without failing the JSON save; next save retries.
- `mutant-omitted-refresh.*`: missing refresh caught by retry assertions.
- `mutant-propagated-failure.*`: failing authoritative save on shadow failure is
  caught by the injected-error test.
- `mutant-off.*`: ignoring rows-off is caught by the full row/metadata comparison.
- `clippy.log`: library clippy with warnings denied passes.

`green-restart-debug.log` initially stopped reopened Node before its delayed
shadow startup. `node-restart-control-red.log` reproduces that failure on the
Node-to-Node control before Rust starts. The final fixture waits for the same
mirror-ready condition before stopping Node, and keeps every identity/row
assertion. Node startup itself can repair thread activity timestamps; those
wall-clock values retain the byte fixture's existing normalization.

No release build was run for this follow-up; combined default-release rerun is
required. The workspace-storage group remains partial. Exact remaining code
and qualification work: creating absent mirrors on fresh directories; upgrading
v1 mirrors; moving aside and rebuilding corrupt disposable mirrors; honoring the
remote rows-off decision; idle retry/checkpoint and replaced-database lifecycle;
full format1/legacy migration and every disk/I/O failure boundary. These are
code/test gaps, not unavailable vendor services. The existing 13-case recovery
suite covers six interrupted format3 save points, marker2-to3 normalization,
second restart, Node reopen and malformed recovery evidence separately.
