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

A receipt written with `runnerExited: false` was never cleared after a cleanup error or a backend death. The first fix (eb9d650d) dropped the flag. Review rejected that: a killed backend can leave the engine alive, and a new send would start a second one on the same session and folder. The flag is back.

- The engine's process group, its leader's start time and the boot id are stored in `command_receipts` (`rust.claude.runner`) under the workspace lease, before the prompt is written. A clean exit removes the row.
- A leftover group is killed before the server serves, and again on the next send or Stop of that thread. Only then is the exit confirmed and the Stop settled. A group that survives 2 s of SIGKILL keeps the thread at 409/503, and the next attempt tries again.
- A leader with another start time, or another boot, means the pid was reused and nothing is signalled.
- Pinned Node does the same cleanup at startup (`server/engine-records.ts`), so the crash test runs both and expects the old engine to end on both. Rust ends it before serving, Node beside its start.
- Tests: `Claude ends the engine a crashed backend left, like pinned Node, then takes a send` and `... a stop` hold the fake CLI on its finish gate, SIGKILL the backend and restart. `a_recorded_group_is_ended_only_while_its_leader_is_the_same_process` covers descendants and pid reuse. `Claude confirms an unconfirmed runner exit on the next send after a restart` and `Claude drops a stale Stop receipt once the branch has moved` get `runnerExited: false` from a trigger that rejects the confirmation.
- Red before the fix: [orphan-red.log](default-dispatch/orphan-red.log). Green, six consecutive runs: [orphan-green.log](default-dispatch/orphan-green.log).
- Changed assertions: the old `stop-unconfirmed` scenario still asserts 503 and 409 while the triggers are in place. After they are dropped it asserted 503 and 409 forever; it now expects 202.

### H2: production limits were fixture limits

| Limit | Before | After |
| --- | --- | --- |
| Cumulative stream output | 64 KiB | none |
| Single line | the remaining output budget | 16 MiB |
| Startup | 30 s | 20 min |

With 16-character deltas, a 6,000-character reply passed and an 8,000-character reply failed ([limits-measure.log](default-dispatch/limits-measure.log), a temporary test that is not committed). Pinned `server/drivers/claude.ts` drives `@anthropic-ai/claude-agent-sdk` `query()` and sets no chat output cap or startup timeout; its only `maxOutputBytes` is for background calls. The 20 min watchdog comes from `TURN_STALL_MS` in `server/index.ts`.

- Red on the old limits: [limits-red.log](default-dispatch/limits-red.log). Green: [limits-green.log](default-dispatch/limits-green.log).
- New tests: `Claude completes a long streamed reply like pinned Node`, `Claude completes a reply that starts after 33 seconds like pinned Node`.

### Watchdog

The test that caught the extension is `claude_runner_renews_only_on_reply_activity_and_bounds_exit`. Its failing case streams blank lines, unknown frames and a replay with no reply, and expects a timeout. Pinned Node renews on runtime events, which by its source these lines do not produce, so the case agrees with Node; Node was not run on it. The test feeds no tool frames, so it does not require the gap below.

### Final run

On f4ff2f04: [status-h1-h2.txt](default-dispatch/status-h1-h2.txt), raw logs in the `h-*.log` files. `cargo fmt --check` exits 1 on two places in `src/workspace_lease.rs` that this branch does not change; the branch only widens `boot_session` to `pub(crate)` there.

Mutants, each with its diff and build exit code:

- Leftover group reported ended without a kill: [mutant-orphan-not-killed.log](default-dispatch/mutant-orphan-not-killed.log). Both crash tests and the `recorded_group` unit test fail.
- Runtime switch ignored: [mutant-switch-ignored.log](default-dispatch/mutant-switch-ignored.log). `Claude dispatch stays off unless OMB_CLAUDE_DISPATCH is 1` fails.

### Open

- No test forces a process cleanup failure, a group that survives SIGKILL, a different boot id, or the 16 MiB line cap. No test orders the group record against the prompt write.
- Only the process group is ended. Pinned Node also ends tagged processes left in the leader's session, on Linux.
- With the switch turned off after a crash, Rust does not look for leftover engines.
- Fixed later: a kill during a bot append left a journal that production startup did not replay, so it refused with `workspace has pending registry recovery`. Red: [sigkill-registry-red.log](default-dispatch/sigkill-registry-red.log), green: [sigkill-registry-green.log](default-dispatch/sigkill-registry-green.log), mutant: [mutant-bot-append-unsettled.log](default-dispatch/mutant-bot-append-unsettled.log). The test leaves the journal with a database trigger, not a real SIGKILL.
- Fixed later: the watchdog renews on every engine event and allows 2 h while a tool runs, as pinned Node does (`turn-watchdog.ts`). Red: [watchdog-red.log](default-dispatch/watchdog-red.log), green: [watchdog-green.log](default-dispatch/watchdog-green.log). Node's CPU-time renewal for shell commands is not ported.

## Engine group identity

Changes after review of f4ff2f04, in `RunnerGroup`:

- An engine whose leader start time or boot id cannot be read at launch is not recorded, and the dispatch fails before the prompt is written. Before, it was recorded without the field and could later be taken for gone while alive.
- `EPERM` from the group kill means gone. Before, it was retried and then reported as still running on every attempt.
- A group is killed only when this boot's id is read and equals the recorded one. A different id means gone; an unreadable one is an error and the next attempt retries. `boot_session()` reads a value on the macOS host used here.
- A group id of 1 or less is refused before any signal.
- `ps` was already called as `/bin/ps`; unchanged.

A record written by f4ff2f04 with a missing field no longer parses. f4ff2f04 was not released.

Pinned Node for the same cases:

| Case | Pinned Node |
| --- | --- |
| Start time unreadable | Records `null` and matches a start within 2 s of the spawn (`server/engine-records.ts:106-112,239`, `server/procs.ts:465`). Spawns anyway. |
| `EPERM` | Signals single pids and ignores errors (`engine-records.ts:228-232`); logs a leftover and keeps the run record (`:224-225`). The sweep does not delay dispatch (`server/index.ts:663`). |
| Boot id | Treats a run as another boot only when both ids exist and differ (`engine-records.ts:172`); otherwise relies on start time and the environment tag. Rust is stricter. |
| pid 1 or less | Never signalled (`engine-records.ts:136`). |
| `ps` path | `/bin/ps` on macOS, `ps` from `PATH` elsewhere (`engine-records.ts:38`). Rust always uses `/bin/ps`. |

Mutants: [mutant-identity-optional.log](default-dispatch/mutant-identity-optional.log), [mutant-eperm-retried.log](default-dispatch/mutant-eperm-retried.log), [mutant-unknown-boot-kills.log](default-dispatch/mutant-unknown-boot-kills.log), [mutant-pgid-one-signalled.log](default-dispatch/mutant-pgid-one-signalled.log). Each fails one new unit test. No mutant or test signals group 1 or another user's group: the checks are tested as pure functions.

No test drives dispatch with an unreadable identity.

Run on 535b2dbd: [status-runner-group.txt](default-dispatch/status-runner-group.txt), raw logs in the `a-*.log` files. The first release builds there failed without `CARGO_PROFILE_RELEASE_STRIP=false` and were rerun with it.

### `ps` that cannot answer

`ps` not starting, or giving anything but a start time or silence with exit 0 or 1, is now an error: nothing is signalled and the next attempt retries. `/bin/ps` reports a missing process as exit 1 with no output, which counts as gone. A program that exits 1 silently for another reason cannot be told apart from that.

Commit 0f3fbc70: [status-ps-error.txt](default-dispatch/status-ps-error.txt), raw logs in the `c-*.log` files, unit tests in [b-probe-process.log](default-dispatch/b-probe-process.log). Mutants: [mutant-ps-error-is-gone.log](default-dispatch/mutant-ps-error-is-gone.log), [mutant-ps-spawn-failure-is-gone.log](default-dispatch/mutant-ps-spawn-failure-is-gone.log).

### Open: flaky crash test

`a_recorded_group_is_ended_only_while_its_leader_is_the_same_process` fails with `EPERM` in about 2 % of `probe_process` runs on macOS: 7 of 300 on f4ff2f04, which added it, and 6 of 300 on 535b2dbd. The test kills the group while its owner cleans it up. `ProbeProcess::stop_group` then gets `EPERM` for a group holding only zombies, one more than the leader it allows for. A temporary trace, not committed, showed this. Neither the test nor `stop_group` was changed. Earlier runs of the suite here passed with this flake present.
