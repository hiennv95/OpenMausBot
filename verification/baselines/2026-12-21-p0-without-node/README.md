# P0 · Rust build and tests without Node

Base: `b4f1e588`. Linux x86_64 cloud machine, rustc and cargo 1.97.0, `CARGO_BUILD_JOBS=4`. A fresh clone of the base with no `node_modules`, a new Cargo target directory per run, and a `PATH` holding no `node`, `npm`, `npx`, `pnpm` or `bun` ([environment](clean-checkout-env.txt)). Only the Cargo registry cache was reused. No user data, token or running app was touched; engines in the tests are fakes.

## Clean release build

| Log | Result |
| --- | --- |
| [clean-release-build-system-sqlite.log](clean-release-build-system-sqlite.log) | `cargo build --locked --release` with Ubuntu's SQLite 3.45.1: builds in 83 s ([environment](clean-checkout-env-system-sqlite.txt), [binary](clean-release-system-sqlite-binary.txt)) |
| [clean-release-build-sqlite-3.54.1.log](clean-release-build-sqlite-3.54.1.log) | Same with a static SQLite 3.54.1 from nixpkgs (`SQLITE3_STATIC=1`, `SQLITE3_NO_PKG_CONFIG=1`, `SQLITE3_LIB_DIR`, `SQLITE3_INCLUDE_DIR`): builds in 83 s |

`tests/sqlite_version.rs` requires SQLite 3.54.0 or newer, and `deny.toml` ignores RUSTSEC-2026-0459 on that condition. Ubuntu 24.04, and so the `ubuntu-latest` runner, ships 3.45.1: that test fails there, and a default Linux build links the affected SQLite. The 3.54.1 build is the one the tests below ran against.

## Rust tests without Node

[cargo-test-without-node-unfiltered.log](cargo-test-without-node-unfiltered.log) is `cargo test --locked --no-fail-fast` on the base: 402 passed, 79 failed. 78 failures need Node or the pinned upstream tree:

- 63 panic with `run Cargo tests through node verification/with-upstream.mjs`.
- 5 fail to start `node`.
- 2 Codex tests run a `#!/usr/bin/env node` fake CLI that cannot start.
- 8 Companion lib tests fail on a `LazyLock` poisoned by a Companion test among the 63. With `OMB_VERIFY_UPSTREAM_SOURCE` pointing at an extracted upstream tree and still no Node, all 23 Companion lib tests pass.

The 79th, `a_ps_that_fails_leaves_the_group_running`, is a Linux difference, fixed below.

`backend/rust/test-without-node.sh` skips the tests in `backend/rust/tests/needs-node.txt` and refuses to run when the list names a missing test or `OMB_VERIFY_UPSTREAM_SOURCE` is set.

| Log | Result |
| --- | --- |
| [test-without-node-default.log](test-without-node-default.log) | Default features: 404 passed, 0 failed, 11 ignored, 33 test targets |
| [test-without-node-all-features.log](test-without-node-all-features.log) | `--all-features`: 510 passed, 0 failed, 12 ignored. Six more tests exist only with `contract-fixture` and need Node; the list tags them |

A list line naming a missing test stops the run with exit 2, for an untagged line in a default run and a `contract-fixture` line in an `--all-features` run; an unknown tag stops it too. With debug info the `--all-features` test build filled the 17 GB of disk left here, since each of the 33 test targets links DuckDB; the runs above used `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0` and `CARGO_INCREMENTAL=0`.

## Linux `ps` answers

procps-ng 4.0.4 exits 1 without a word for an unused pid such as `i32::MAX`, so `started` reports no such process, and the macOS assertion that it errors failed on Linux. On Linux the test now expects no process for `i32::MAX` and an error for pid 0, which procps-ng rejects on stderr. Other platforms keep the original assertion.

| Log | Result |
| --- | --- |
| [ps-linux-red.log](ps-linux-red.log) | Base test on Linux: fails at `started(PS, i32::MAX).is_err()` |
| [ps-linux-green.log](ps-linux-green.log) | Passes |
| [ps-linux-mutant-absent-only-on-exit-0.log](ps-linux-mutant-absent-only-on-exit-0.log) | `Some(0 \| 1)` reduced to `Some(0)`: caught |
| [ps-linux-mutant-ignore-stderr.log](ps-linux-mutant-ignore-stderr.log) | Absent answer no longer requires empty stderr: caught |

## Room cleanup and Clippy 1.97

Clippy 1.97 rejects the `fold` in `prune_groups` and suggests `.any(...)`, which stops at the first room that held the bot. The loop now uses `changed |= ...`, so every room is still visited. `deleting_a_bot_leaves_it_in_no_room_of_an_inline_workspace` covers it without Node.

| Log | Result |
| --- | --- |
| [room-prune-green.log](room-prune-green.log) | Passes |
| [room-prune-mutant-clippy-any.log](room-prune-mutant-clippy-any.log) | Clippy's `.any(...)`: caught, the second room keeps the deleted bot |
| [room-prune-mutant-assign.log](room-prune-mutant-assign.log) | `changed =` instead of `changed \|=`: caught, nothing is saved |

## Reference extraction

`verification/with-upstream.mjs` streamed `git archive` into `tar` with `pipeline`. The child's stdin is a duplex socket whose readable side never ends, so `pipeline` reported `ERR_STREAM_PREMATURE_CLOSE` after both processes succeeded. The same error stopped the `backend-contracts` job of the 19/12 CI run. The script now writes the archive to a file in its temporary directory, extracts it and deletes it.

| Log | Result |
| --- | --- |
| [with-upstream-red.txt](with-upstream-red.txt) | Base script, Node 22.24.0 and 26.13.0, three runs each: 6 of 6 fail |
| [with-upstream-green.txt](with-upstream-green.txt) | Fixed script, same runs with a stub `pnpm`: 6 of 6 hold 11,620 files (the 11,614 non-`enterprise/` files of the pinned tree and the 6 copied fixtures), no `enterprise/`, archive removed, temporary directory removed |

The stub `pnpm` stood in for the frozen install, which this machine cannot run: its proxy refuses `cdn.sheetjs.com`, a host in the upstream lockfile.

## Local checks before commit

`git diff --check`, `cargo fmt --check`, and Clippy with `-D warnings` for the default, `--no-default-features`, `companion-direct`, `contract-fixture` and `--all-features` sets passed, as did the default and `contract-fixture` release builds.

[cargo-deny.log](cargo-deny.log): `cargo deny --locked check` with cargo-deny 0.20.2 fails on crates that only the `data` feature pulls in through DuckDB: `tiny-keccak` (CC0-1.0) and `webpki-roots` (CDLA-Permissive-2.0, a build dependency of `libduckdb-sys` through `ureq`) were outside the license allowlist, and `chrono`, through `arrow`, is reported unmaintained (RUSTSEC-2026-0543). `deny.toml` checks all features. On the user's decision of 21/12, `deny.toml` keeps `all-features = true`, allows CC0-1.0 only for `tiny-keccak@2.0.2` and CDLA-Permissive-2.0 only for `webpki-roots@1.0.12`, the `Cargo.lock` versions, and temporarily ignores RUSTSEC-2026-0543, tracked in `tasks/todo.md`. Neither crate is linked into `omb-backend`: `tiny-keccak` comes through a proc macro and `webpki-roots` is a build dependency of `libduckdb-sys`.

| Log | Result |
| --- | --- |
| [cargo-deny-exceptions-green.log](cargo-deny-exceptions-green.log) | Advisories, bans, licenses and sources pass |
| [cargo-deny-exceptions-mutant-tiny-keccak-version.log](cargo-deny-exceptions-mutant-tiny-keccak-version.log) | Exception moved to `tiny-keccak@2.0.1`: licenses fail |
| [cargo-deny-exceptions-mutant-webpki-roots-version.log](cargo-deny-exceptions-mutant-webpki-roots-version.log) | Exception moved to `webpki-roots@1.0.11`: licenses fail |
| [cargo-deny-exceptions-mutant-no-chrono-ignore.log](cargo-deny-exceptions-mutant-no-chrono-ignore.log) | RUSTSEC-2026-0543 not ignored: advisories fail |

A passing `cargo deny` says nothing about the SQLite a packaged Linux binary loads; that stays open.

Not run here: `pnpm lint`, Vitest, the `.mjs` tests, the differential suites, the Node-calling Rust tests and the packaged checks. They need the pinned upstream install.
