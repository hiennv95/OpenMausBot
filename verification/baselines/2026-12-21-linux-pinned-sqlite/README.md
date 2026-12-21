# Linux · static SQLite 3.54.1

Base: `8a589b89`. Ubuntu 24.04.5 x86_64 cloud machine with system SQLite 3.45.1 installed, rustc and cargo 1.97.0, `CARGO_BUILD_JOBS=4`, no `node`, `npm`, `npx`, `pnpm` or `bun` on `PATH`. No user data, token or running app was touched. The user approved linking SQLite 3.54.1 statically on 21/12 for RUSTSEC-2026-0459.

## Shared build step

`backend/rust/pinned-sqlite.sh run <command>` fetches `https://sqlite.org/2026/sqlite-src-3540100.zip`, stops unless its SHA-256 is `387e7f6cad4797b17848c07d453dc6606917bb356a6cfe5a3abafd38c240c71b`, checks `VERSION` and `SQLITE_SOURCE_ID`, generates the amalgamation with the bundled `jimsh`, builds `libsqlite3.a` and runs the command with `SQLITE3_STATIC=1`, `SQLITE3_NO_PKG_CONFIG=1`, `SQLITE3_LIB_DIR` and `SQLITE3_INCLUDE_DIR`. The library keeps FTS3, FTS4, FTS5, R-tree, math functions, column metadata, `dbstat`, unlock notify, secure delete, `soundex` and `MAX_VARIABLE_NUMBER=250000`, which Ubuntu's SQLite also enables; pinned Node creates FTS5 tables. The CI job `backend-contracts` now runs this step instead of reading the system SQLite and checks the release binary with `pinned-sqlite.sh verify`.

This machine's proxy refuses `sqlite.org`, so the runs here used `PINNED_SQLITE_ARCHIVE` with the same archive taken from the nixpkgs binary cache, whose pinned hash decodes to the SHA-256 above. The download path itself was not exercised.

| Log | Result |
| --- | --- |
| [digest-mismatch.log](digest-mismatch.log) | The archive with one byte appended: stops before building |
| [download-refused-here.log](download-refused-here.log) | The download refused by this machine's proxy: stops with curl's error |
| [sqlite-build.log](sqlite-build.log) | Pinned archive: library built in 37 s, no output |

## The binary reports its SQLite

No existing route or command reported the linked SQLite, so `omb-backend sqlite-version` prints `sqlite_version()` and `sqlite_source_id()`, one per line, and exits. The desktop starts the backend with no arguments, so nothing else changes.

| Log | Result |
| --- | --- |
| [red.log](red.log) | `the_backend_binary_reports_the_sqlite_it_links` on the base: the binary starts the server instead |
| [green.log](green.log) | Passes with the command |
| [fts5-green.log](fts5-green.log) | `linked_sqlite_has_the_full_text_search_pinned_node_creates` passes |
| [fts5-mutant-no-fts5.log](fts5-mutant-no-fts5.log) | Pinned build without `-DSQLITE_ENABLE_FTS5`: `no such module: fts5` |

## Release binary

`pinned-sqlite.sh verify` fails unless `readelf -d` succeeds, lists no `libsqlite3`, and the binary answers `sqlite-version` with the pinned version and source ID within 30 s.

| Log | Result |
| --- | --- |
| [verify-release.log](verify-release.log) | Default release build: no shared SQLite, runs 3.54.1 with source ID `2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76` |
| [release-readelf-d.txt](release-readelf-d.txt) | Needs only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6` and the loader |
| [runtime-ld-debug.txt](runtime-ld-debug.txt) | `LD_DEBUG=libs` while it answers: those four libraries load, no SQLite library |
| [release-sha256.txt](release-sha256.txt) | SHA-256 of the release binary checked here |
| [verify-mutant-system-sqlite.log](verify-mutant-system-sqlite.log) | A release build against Ubuntu's SQLite: rejected for `libsqlite3.so.0` |
| [verify-mutant-no-subcommand.log](verify-mutant-no-subcommand.log) | A release binary built before `sqlite-version` existed: rejected after 30 s |
| [verify-mutant-wrong-version.log](verify-mutant-wrong-version.log) | An executable that reports 3.54.0: rejected |

## Tests and checks with the pinned SQLite

See [summary.txt](summary.txt), all passing: `git diff --check`, `cargo fmt --check`, Clippy with `-D warnings` for the default and `--all-features` sets, the default release build and its SQLite check, [Rust tests without Node with default features](test-without-node-default.log) (406 passed, 0 failed) and [with all features](test-without-node-all-features.log) (512 passed, 0 failed), including the SQLite, storage and recovery tests that need no Node, and [`cargo deny --locked check`](cargo-deny.log) on all features.

## Still open

The Linux package does not ship `omb-backend` yet: `electron-builder.yml` has no entry for it, though `electron/rust-server-child.mjs` looks for it in the resources folder. Until packaging takes its binary from this build step and `pinned-sqlite.sh verify` passes on the binary taken from the package on a clean Ubuntu 24.04, the Linux release blocker stays open. The SQLite, storage and recovery tests that need Node, and the CI workflow itself, were not run here.
