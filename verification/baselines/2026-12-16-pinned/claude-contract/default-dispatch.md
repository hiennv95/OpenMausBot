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

## Addendum: upstream issues and later commits (read only)

This change moves ported code; it ports no new Node behaviour, and it adds no deviation from Node.

Searched `milind-soni/OpenMausBot` issues (all states) for: claude stop, claude turn, approval,
permission card, claude resume session, sendId, interrupt turn, claude stream reply, redact credential,
claude signed out, steer. Checked commits after the pin on `server/drivers/claude.ts`,
`claude-env.ts`, `claude-ask.ts`, `shared/redact.ts`, `server/turn-stop.ts`.

| Upstream | Finding for the Rust dispatch path | Action here |
| --- | --- | --- |
| [#9949](https://github.com/milind-soni/OpenMausBot/issues/9949) CJK stall | A client bug (`src/lib/stream-pacer.ts`). Node and Rust both send a space-free CJK delta before the turn ends | Test added |
| [#9950](https://github.com/milind-soni/OpenMausBot/issues/9950) overlapping redaction | Reproduced on the pinned `shared/redact.ts`. Bearer case is fixed on `rust/bearer-redaction` (`a19bdf68`); the URL, key-value and flag cases were not checked there | Not duplicated |
| [`40ce3988`](https://github.com/milind-soni/OpenMausBot/commit/40ce3988) (#9706) mask `ya29.` tokens | Missing from Rust on this branch. The `rust-ask-grants` worktree already edits `credentials.rs` for it | Not duplicated |
| [#3323](https://github.com/milind-soni/OpenMausBot/issues/3323) watchdog stops a long tool | The Rust watchdog resets on text and approvals only, not on tool activity (read from code, not run) | Left open |
| [#6270](https://github.com/milind-soni/OpenMausBot/issues/6270) "claude exited null before result" | No reproduction steps upstream | None |

Added test: `Claude streams a space-free CJK delta before the turn ends` (contract binary 23/23 for the
whole file, default binary 19/19 for the `Claude` pattern). Injected defect: live deltas without an
ASCII space are dropped; that test fails (`mutant-delta-waits-for-space.log`).

The `rust-state-models` branch reports Rust-only hangs while a permission card is open
(`asks.rs` waits for the vote without reading the engine). It applies to the default build once the
switch is on, and is not fixed here.

## Review items H1 and H2

### H1: a Stop could stay unsettled forever

A receipt written with `runnerExited: false` was never cleared after a cleanup error or a backend death, so every later send returned 409 and Stop returned 503. The flag is gone: a receipt that outlives its turn is settled by the next Stop or the next send. A cleanup failure during Stop now settles the turn and logs the cause.

- Red on the old code: [stuck-stop-red.log](default-dispatch/stuck-stop-red.log), both new tests `409 !== 202`.
- New tests: `Claude settles an interrupted Stop on the next send after a restart`, `Claude drops a stale Stop receipt once the branch has moved`.
- Changed assertions: the `stop-unconfirmed` scenario (`Claude Stop refuses recovery without a persisted runner exit`) asserted 503 on Stop and 409 on send with no way out. That asserted the defect, so the two tests above replace it. Its trigger on the receipt update went with the update it blocked. The 503 and 409 assertions while digest writes still fail are unchanged.

### H2: production limits were fixture limits

| Limit | Before | After |
| --- | --- | --- |
| Cumulative stream output | 64 KiB | none |
| Single line | the remaining output budget | 16 MiB |
| Startup | 30 s | 20 min |

With 16-character deltas, a 6,000-character reply passed and an 8,000-character reply failed ([limits-measure.log](default-dispatch/limits-measure.log), a temporary test that is not committed). Pinned `server/drivers/claude.ts` drives `@anthropic-ai/claude-agent-sdk` `query()` and sets no chat output cap or startup timeout; its only `maxOutputBytes` is for background calls. The 20 min watchdog comes from `TURN_STALL_MS` in `server/index.ts`.

- Red on the old limits: [limits-red.log](default-dispatch/limits-red.log). Green: [limits-green.log](default-dispatch/limits-green.log).
- New tests: `Claude completes a long streamed reply like pinned Node`, `Claude completes a reply that starts after 33 seconds like pinned Node`.

### Final run

Exit codes and counts: [status-h1-h2.txt](default-dispatch/status-h1-h2.txt); raw logs are the `h-*.log` files. `cargo fmt --check` exits 1 on `src/workspace_lease.rs` only, which this branch does not change. The `contract-fixture` gate count stays 169.

An earlier run failed in all four feature sets on `claude_runner_renews_only_on_reply_activity_and_bounds_exit`, because the change then renewed the watchdog on every stream line. That part was removed; the test is unchanged.

### Open

- No test forces a process cleanup failure, and none covers the 16 MiB line cap.
- A backend killed outright can leave the engine process running. A later send can then start a second one on the same session.
- Pinned Node's watchdog is renewed by any runtime event and allows 2 h while a tool runs (`turn-watchdog.ts`). Rust renews only on reply activity, so a tool running silently for 20 min is cut off.
