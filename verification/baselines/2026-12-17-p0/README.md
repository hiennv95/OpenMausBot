# Claude send and persistence on the default release build

Binary: `cargo build --locked --release`, default features (no `contract-fixture`), built with
`CARGO_PROFILE_RELEASE_STRIP=false` (`rust-objcopy` is not on `PATH` here). sha256 in
`release-binary.sha256`. Run with `OMB_CLAUDE_DISPATCH=1` against throwaway data directories seeded by
`task-rollback.mjs`; the repository's fake Claude CLI is the engine. No live data, no real Claude CLI.
Pinned Node is `verification/upstream.lock` (0674580e), prepared once with `with-upstream.mjs` and reused.

## What changed

- `backend/rust/tests/differential/conversation-writes.test.mjs`: one new test,
  `Claude plain send persists the transcript rows pinned Node writes`. It sends one message to pinned
  Node and to the Rust default build, waits for `turn.completed`, stops both servers, reads
  `messages.db` and compares, row by row: role, kind, text, `requestPending`, `requestCancelled`,
  `turnTerminal`, `turnSucceeded`, whether a `sendId` is stored, the parent row and the request row.
- No Rust source changed. The plain send path (`turn_target.rs` -> `claude_dispatch.rs` ->
  `history.rs`) is already outside `contract-fixture`; the commits `659a8ba7`/`10fe32e4` of the
  default-dispatch session are in this branch's history. Nothing under `src/` was touched here.

## Results

| Check | Result | Log |
| --- | --- | --- |
| Send, streamed reply, persisted rows vs pinned Node | pass (4 of 4: persist, CJK delta, long reply, 33 s start) | `differential-send.log`, `differential-persist.log` |
| Switch unset (and `=0`): `503 {"error":"message dispatch is unavailable"}`, no CLI launched, `/interrupt` 404 | pass | `switch-off.log` |
| Mutant `stays-pending` (settled user row keeps `requestPending: true`) | caught by the new test | `mutant-stays-pending.log`, `mutants/stays-pending.diff` |
| Mutant `send-id-dropped` (send path stores no `sendId`) | caught by the new test | `mutant-send-id-dropped.log`, `mutants/send-id-dropped.diff` |
| Mutant `empty-reply-stored` (reply row persisted with text `''`) | caught by the new test | `mutant-empty-reply-stored.log`, `mutants/empty-reply-stored.diff` |

The first `send-id-dropped` run ended in a stream timeout, not an assertion; it was rerun and the
logged result is the assertion failure (`sendId: 'undefined'` vs `'string'`).
Pre-existing: the default-dispatch session killed a fourth mutant (switch ignored) with the existing
`Claude dispatch stays off` test.

## The switch has no Node counterpart

Pinned Node has no dispatch switch, so there is no refusal in Node to match when
`OMB_CLAUDE_DISPATCH` is unset. The negative test pins the Rust contract instead
(503, `message dispatch is unavailable`). If a different refusal is wanted, that is a decision, not a
differential.

## Host load, and what that did to the runs

The machine ran at a load average of ~52 on 10 cores for the whole session (other sessions' builds
and test runs, a Claude helper process at ~500% CPU). The committed tests use 5 to 30 s waits and
failed on boot timeouts before reaching any assertion (see below). All differential runs here use a
temporary copy of the test file with longer harness waits (`slow-host-harness.diff`: `waitFor`
x24, SSE `until` x12, request/boot timeouts, test timeouts, plus stall logging). No assertion or
comparison was changed. The committed file is unchanged apart from the new test.

Full `-Claude` differential, default release binary (`differential-claude-all.log`): 27 tests,
12 pass, 14 fail, 1 other. Each failure was rerun alone in a fresh process
(`isolated/`, `differential-claude-rerun.log`):

- Pass alone: exact and stale Stop; Stop retries after a crash; Stop leaves newer Node writes;
  Stop persists cancellation; graceful shutdown; SQLite rejects its digest; discovery race (read-ack,
  config-change); Ask-mode permission cards; crashed-backend then send; the earlier persist and
  stream tests.
- Intermittent: `discovery allows another thread to confirm its cursor` and `crashed backend left ... then
  takes a stop` each passed on 1 of 3 isolated attempts. `Claude completes a reply that starts after
  33 seconds` passed once (189 s, `differential-send.log`) and failed in the full run and in isolation
  (`isolated/12.log`).
- Cause of the stalls, measured: the stalled Rust server wrote the bot activity row
  `error: Could not start Claude.` and no `turn.started`. `engine/claude_invocation/probe.rs:42` gives each
  `--version` and `--help` probe 8 s. On this host the fake CLI's `--version` alone takes 6.6, 7.0 and 8.6 s
  of wall time for 0.3 s of CPU (`node server/testing/fake-claude-cli.ts --version`, three runs, load
  average 52). The probe timeout is straddled by cold-start time, so launches fail at random. engine-parity
  owns that file. I did not change it and did not check Node's equivalent timeout.
  Separate question for them: on a failed launch Rust emits no `turn.started`/`turn.completed`
  runtime events here, while the `discovery-failure` scenario expects Node's
  `turn.started, runtime.error, turn.completed`; I did not chase it.
- `paired Claude text keeps its item identity...` failed in every run with `ECONNRESET` from a fixed
  5 s request timeout in the companion rig, not an assertion.

I cannot call the existing Claude differentials green on this host; I can say each one that
was rerun alone either passed or failed on a harness or probe timeout.

## Rust gates

`cargo test --locked` (default features): the `omb-backend` unit binary ran 101 passed, 1 failed, 3 ignored
(`cargo-test-default.log`). The failure is
`template_privacy::credentials::tests::scales_on_the_inputs_that_used_to_stall_the_node_server`, a 10 s
wall-clock bound at `credentials.rs:421`, outside this slice; `cargo test` stopped there, so the
integration targets were rerun with `--no-fail-fast` (`cargo-test-default-nofailfast.log`).
`cargo clippy --locked --all-targets -- -D warnings`: exit 0 (`clippy-default.log`).
Results of the remaining gates are appended below by the final commit.
