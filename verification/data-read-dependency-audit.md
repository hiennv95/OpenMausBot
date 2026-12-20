# Data read migration: dependency and fixture audit

Update 2026-12-20: the read slice is implemented behind the opt-in `data` cargo feature with the bundled `duckdb` crate pinned to `=1.10506.1` (DuckDB 1.5.6); the default release is unchanged and still answers 503. See `verification/baselines/2026-12-20-data-mount/README.md`. The paragraphs below describe the state before that change.

Status (2026-12-19): not implemented. No dependency, SQL engine, dynamic loader or runtime Data mount is added by this audit. Rust still returns HTTP 503 for functional Data calls. Claude dispatch remains opt-in under #9726.

The installed pinned Node package `@duckdb/node-api` 1.5.6-r.1 includes `libduckdb.dylib`. It is a universal x86_64/arm64 library and exports the public C client API, including prepared-statement classification, extraction, query, interrupt and cleanup functions. Exact path, byte size, architectures and symbol-presence verdicts are recorded in `verification/baselines/2026-12-19-data-read/library-audit.json`. These commands inspect only repository dependencies. Rust currently depends on neither `duckdb`, `libduckdb-sys` nor `libloading`.

The existing packager `scripts/prepare-duckdb.mjs` stages native platform libraries with Node's bindings, removes the unused macOS architecture and signs the staged library. Its file names are `libduckdb.dylib`, `libduckdb.so` and `duckdb.dll`. Node locates the dependency from its own node_modules, `OMB_DUCKDB_DIR`, or packaged resources. A Rust integration must reuse that installed dependency and packaging contract without requiring the library for ordinary backend startup when Data is absent.

The official [duckdb-rs build documentation](https://github.com/duckdb/duckdb-rs/blob/main/README.md) describes two client approaches: link an existing library with `DUCKDB_LIB_DIR`, or build bundled DuckDB from C++ source. Direct startup linkage would make an absent Data driver prevent the backend itself from starting. Bundled compilation adds a large engine build and the high-level client's Arrow dependency tree. Neither route has been added or benchmarked here. No major dependency build was attempted.

Optional runtime loading of this existing library may fit the current installed-driver model, but it needs safe, version-matched published bindings and a reviewed loader/ownership wrapper. Handwritten ABI declarations and extension-only initialization are not substituted for a supported client binding. Windows/Linux packaging, version mismatch, missing symbol/driver behavior and handle cleanup must be verified before claiming portability. No Node subprocess fallback may be presented as a Rust port.

## Pinned executable evidence

`verification/data-read-oracle.mjs` imports unchanged pinned Node modules through `OMB_VERIFY_UPSTREAM_SOURCE`. It creates a temporary bot directory and an actual DuckDB file containing only three synthetic sales rows. It runs:

- `data_describe {}`: saved-card/table catalog, including the sales table and row count;
- `data_describe {target:"sales"}`: names/types and Node's null percentage, approximate uniqueness, min/max and sample statistics;
- `data_sql SELECT … GROUP BY ALL …`: exact synthetic result rows and `omb_results.q_1` result-table identity;
- `DELETE FROM sales`: a tool error with `write_refused`;
- a fabricated outside-grant `read_csv` expression: a tool refusal;
- an expired turn: `assertActive` rejects the call.

All files are fixture-owned and removed in `finally`; no connectors, real data or credentials are involved. `verification/baselines/2026-12-19-data-read/node.json` preserves the complete actual Node results, including volatile timings. `node.log` is empty. `oxlint.log` records the oracle check.

`backend/rust/examples/data_read_gap.rs` starts Rust's real capability router in-process. A valid Data capability gets 503 for all five functional scenarios; wrong-kind/forged/revoked capabilities still produce 403/401/401. It prints response bodies and statuses, never bearer values, then intentionally fails the first parity gate requiring Node's 200 tool envelopes. `rust-red.log` records this known gap. This is an explicit manual failing fixture, not a passing integration or a default-release test. It does not compare successful result bodies because Rust cannot yet reach them. After adding a driver, retain the status assertion and add exact semantic comparisons for Node's results, database changes and authorizations, with only documented clock nondeterminism normalized.

Reproduce with a default-feature build and Node 24+ selected by its absolute executable path (for example `/Volumes/CORSAIR/Cellar/node/26.13.0/bin/node` on this fixture host). Related Rust phone fixtures also require `OMB_TEST_NODE="$(node -p 'process.execPath')"` because their cleared child PATH intentionally excludes developer tools:

```sh
node verification/with-upstream.mjs node verification/data-read-oracle.mjs > /tmp/data-read-node.json
CARGO_BUILD_JOBS=4 cargo run --manifest-path backend/rust/Cargo.toml --example data_read_gap -- /tmp/data-read-node.json
```

The second command is expected to exit nonzero until Data calls are implemented. Earlier fixture setup failures are retained separately. No Rust production behavior changed and no mutant/green claim is made for this unimplemented group.

## Minimum complete next slice

A safe read implementation needs the bot directory bound to the active capability, not to a caller-supplied filename, and the workspace lease kept valid across reads. It must recheck turn authority before and after a query and interrupt on Stop/revocation. Opening a database must apply Node's memory/thread/temp/extension settings and SQL restrictions before executing any user SQL; read-like statements can still access external files/functions unless the database policy blocks them.

Node's `data_sql SELECT` is not physically read-only: it materializes a persistent table in `omb_results` and allocates the next result name through the Data sheet. A complete equivalent must preserve that internal result lifecycle while refusing unported arbitrary writes/import/export/chart operations explicitly. Returning rows from an unrelated read-only query is insufficient parity. Catalog/schema output also requires Node's relation-name resolution, reserved-name handling, count/statistics limits, scalar/type conversion, bounded results and errors.

After the binding and policy boundaries are ready, the vertical fixture must launch the default binary with the fake Claude CLI, mount an actual Data MCP stdio proxy, call these handlers against the fixture database, verify the stored tool result, exercise wrong-kind/other-bot/expired capabilities and prove denied mutations leave the file unchanged. Add behavior mutants for grant/SQL-policy bypasses, stale capability acceptance, incorrect per-bot path and result/schema changes. Keep Data unmounted until this functional path exists; catalog or 503 stubs do not qualify it.
