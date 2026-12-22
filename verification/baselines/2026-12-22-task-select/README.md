# B1: create and select tasks

Differential evidence for `POST /api/bots/:id/tasks` (pinned Node v0.1.213, `7e949472`, `server/routes/tasks.ts:215-281`)
on the default binary, format 2 and 3, owner and paired phone.

Test file: `backend/rust/tests/differential/task-select.test.mjs` (99 tests). Each case runs on pinned Node and on Rust against
the same seeded workspace and compares status, body, the saved task record, restart and Node reopen.

## Logs

- `red.log`: the new file against a binary built from `2381bea7` without the source change: 99 tests, 12 pass, 87 fail, 0 skipped.
  All 11 top-level tests fail.
- `green.log`: `task-select`, `task-writes`, `conversation-writes`, `snapshot-resume` and `state-sequences` with the change:
  308 tests, 303 pass, 0 fail, 3 skipped, 2 todo. The skips are opt-in switches in `conversation-writes.test.mjs`
  (`OMB_RSS_LOG`, `OMB_RUN_CREATION_SMART_SETUP_GAP`) and the todos were already marked; none comes from an unset `OMB_RUST_*_BIN`.
- `mutant.log`: the creation key ignores the paired phone's device; the phone test fails (2 of 2).
- `clippy-default.log`, `clippy-all.log`: `cargo clippy --all-targets [--all-features] -- -D warnings`, exit 0.
- `unit-registry.log` (32 pass, 1 ignored), `unit-task-rollback.log` (3 pass, 1 ignored): run through `verification/with-upstream.mjs`.
  `cargo fmt --check` is clean.

## What was different, and is now the same

| Node behaviour | Rust before |
| --- | --- |
| a saved new-thread model is the task's model when it can run (`routes/tasks.ts:271`, `host/own-threads.ts:75`, `thread-model.ts`) | ignored with explicit `select`/`approvalMode`; 409 otherwise |
| the pick is ignored when its engine is removed, disabled, signed out or without a CLI and the bot's own model is ready | 409 |
| `cwd` (`bot-cwd.ts`), `projectId`, `quiet`, `prepare`, unknown body keys, non-string title | 400 "unsupported task creation request" |
| `approvalMode: full` 403, other values 400, non-object body 400, invalid JSON 400, 1 MB body limit | 400 for all, 8 KB limit |
| a paired phone may create tasks, with its own creation key per device | "no route" |
| a storage failure answers "Couldn't save the new thread: OpenMausBot couldn't write bots.json." | "couldn't create that task" |

## Still different or untested

- `prepare: true`: Node prepares a hidden conversation when the machine has memory for it; Rust always answers `{"prepared":null}`,
  Node's answer when it may not. The test requires exactly that. A prepared conversation Node left behind is not hidden or removed when Rust
  opens the workspace (Node removes it at its next start): not tested, not fixed.
- A saved pick on an engine whose availability Rust cannot establish (any driver but `claudeAgent`) or on another driver than the bot's: 409, as before.
  A pick with `effort` or `variant` is also refused.
- Write failure on format 2 and a failed `fsync` are not exercised; format 3 uses a SQLite trigger.
- `OMB_SHARED_WORKSPACE_FULL_ACCESS` is ignored by the desktop parent in Node, so `approvalMode: full` is always 403 here.
