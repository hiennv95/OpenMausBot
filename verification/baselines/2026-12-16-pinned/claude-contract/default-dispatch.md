# Claude dispatch in the default Rust build

Base `e85d99c3`. Code commit: `Build Claude dispatch by default behind OMB_CLAUDE_DISPATCH`
(plus a follow-up that restores `src/workspace_lease.rs` to its base form). Raw logs: `default-dispatch/`.

## Result

- Runtime switch `OMB_CLAUDE_DISPATCH=1`, off otherwise. It replaces `OMB_CONTRACT_CLAUDE_DISPATCH`.
- `feature = "contract-fixture"` gates in `src` + `tests`: 244 before, 169 after.
- Code and tests: 17 files, +288 / -308 against the base.

## Commands and results

Run from `backend/rust` with `OMB_VERIFY_UPSTREAM_SOURCE` pointing at an already prepared pinned
checkout, `CARGO_PROFILE_RELEASE_STRIP=false`. Exit codes are in `default-dispatch/status.txt`.

| Command | Result |
| --- | --- |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| `cargo test --locked` | 350 passed, 0 failed, 8 ignored |
| `cargo clippy --locked --all-targets --no-default-features -- -D warnings` | exit 0 |
| `cargo test --locked --no-default-features` | 338 passed, 0 failed, 8 ignored |
| `cargo clippy --locked --all-targets --features=contract-fixture -- -D warnings` | exit 0 |
| `cargo test --locked --features=contract-fixture` | 452 passed, 0 failed, 8 ignored |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | exit 0 (also after the restore) |
| `cargo test --locked --all-features` | 452 passed, 0 failed, 8 ignored |
| `cargo build --locked --release` | exit 0 |
| `CARGO_TARGET_DIR=target/contract-fixture cargo build --locked --release --features contract-fixture` | exit 0 |
| `node --test --test-concurrency=1 tests/differential/conversation-writes.test.mjs` | 22/22, 0 skipped |
| `node --test --test-concurrency=1 tests/differential/task-writes.test.mjs` | 57/57, 0 skipped |
| `OMB_RUST_DISPATCH_BIN=$PWD/target/release/omb-backend node --test --test-concurrency=1 --test-name-pattern=Claude tests/differential/conversation-writes.test.mjs` | 18/18, 0 skipped |
| `cargo fmt --check` | **exit 1**, only `src/workspace_lease.rs`, which this change does not touch |

The 8 ignored tests were already marked ignored.

## Injected defects

Each was built into `target/mutant` with default features, run, then reverted with `git checkout`.

| Defect | Killed by | Log |
| --- | --- | --- |
| `Dispatch::opt_in` ignores the switch | `Claude dispatch stays off unless OMB_CLAUDE_DISPATCH is 1` (got 202, wanted 503) | `mutant-switch-ignored.log` |
| `TurnHooks::dispatch` drops the ask handler | `Claude Ask-mode permission cards match pinned Node` (event wait timed out) | `mutant-asks-unwired.log` |
| Stop no longer sets `requestCancelled` | all 5 tests matching `Claude Stop` | `mutant-stop-not-persisted.log` |

A first attempt at the third defect did not compile, so its run reused the previous mutant binary.
That run was discarded and its log overwritten.

## Changed, normalised or loosened

- No existing assertion was removed or relaxed, and no test skipped.
- `conversation-writes.test.mjs`: env var renamed; Claude launches take `OMB_RUST_DISPATCH_BIN`
  (default: the contract binary); the paired-device launch also sets `OMB_COMPANION_DIR`; the words
  "through the contract-gated route" left one test title; one test added (switch off).
- Text: the refusal sent to Claude for an unhandled tool request is now "Tool approval is unavailable."
  (was "... in the Rust fixture."). The log "fixture thread read state failed" is now
  "thread read state could not be saved".
- `PROVIDER_PREFIXES` and `provider_key_spans` are exported on Unix, not only with the fixture.
- `Approvals` became `TurnHooks` and now carries the fixture-only steering and recorder.

## Left open

- With the switch on, the turn limits are the contract route's: 30 s before first activity,
  64 KiB of total engine output, 20 min inactivity. Real turns can exceed 64 KiB.
- Only plain sends dispatch. Follow-ups (steer, queue, restart) and `dataContext` still answer 503.
- Not exercised on the default binary: approve and Stop from a paired device, and the rest of
  `conversation-writes` and `task-writes` (only the `Claude` pattern ran against it).
- No differential runs a `--no-default-features` binary. Non-Unix targets were not built.
- Every engine run used the fake Claude CLI; no real Claude CLI and no live data.
- The pinned upstream checkout was reused as handed over; it has no git metadata to re-check the SHA.
