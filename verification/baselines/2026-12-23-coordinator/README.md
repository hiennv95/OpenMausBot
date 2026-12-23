# Coordinator, commit 1: the asking side of `runtime_record`

What it proves: a bot's turn that hands work to a teammate leaves, in `runtime.db`, the rows pinned Node v0.1.213
(7e949472) leaves, field by field, for the same scripted sequence; and a store the Rust writer is killed on is one
both writers open. Nothing serves it yet: no tool, no route, no capability is advertised.

## What is compared

`backend/rust/tests/differential/runtime-coordinator.test.mjs` (rig: `runtime-record-rig.mjs`, writer:
`backend/rust/examples/runtime_record.rs`) plays one sequence through pinned Node's `RuntimeCoordinator` over a
temporary data folder and through the Rust writer over another, with the same fixed clock, then compares every row of
`assignments`, `assignment_events` and `inbox`, what each `enqueue` answered (including the refusal words) and what
each `status` read returned. Ids and times are named as the existing test names them.

- 49 named sequences: answered, failed, stalled, route closed, stop by the person (conversation, one thread, one
  hand-off), stop memory (kept, other words, forgotten), rework, own thread, ancestors, two bots asking each other (three
  states), host hold, depth, request, total, execution, failure-in-a-row and wake limits, notices, consults, polls,
  turns taking turns, status of an unknown id.
- one test of a sequence refused at least five different ways, answers compared word for word.
- generated sequences: 120 of 40 steps from seed 20261223 (`OMB_SEED`, `OMB_SEQUENCES` change them; the seed is
  printed and a mismatch prints its seed and its steps). Also run once with `OMB_SEED=777 OMB_SEQUENCES=400`: all equal.
- kill -9: for every third step of a generated sequence the writer is stopped before that step and killed with
  SIGKILL; the store must pass `integrity_check`, the row/column invariants, equal Node's rows for the same prefix, and
  open under Rust and under Node. A second test kills a 400-step run after 5..200 steps while it is still writing.
- restart: Rust-only (Node resumes, Rust does not): every live row ends `failed`/`interrupted` with the reason, and Node
  finds nothing to resume.
- Rust unit tests: stop memory lasts a day and no longer; restart; status reader.

## Logs

- `red.log`: the new tests against the writer as it was (module unchanged; the example's script protocol already
  extended, so the failures are rows and words, not a missing protocol): 48 of 52 fail; the 4 that pass are refusals the module already worded as Node does.
- `green.log`: runtime-record (15), runtime-coordinator (55) and handoff-run, -edges, -files, -stop (53): 123 pass.
- `defect.log`: the clause that counts hand-offs that ended before the asker's own turn did was removed from the
  module; two tests fail, the generated one at seed 20261231 (index 8). Reverted.

Also run, clean: `cargo fmt --check`; clippy `--all-targets -- -D warnings` with default, `--all-features` and
`--no-default-features`; `oxlint --deny-warnings .`; `cargo test --lib`: 253 pass, 31 fail, all 31 named in
`backend/rust/tests/needs-node.txt` (they need pinned Node and were run without it; none touches this change).

## Where Rust differs from Node (deliberately, not yet written, or not compared)

- Rust runs no turn: a waiting asker whose hand-offs all came back is written `resume` with event `resume_due`, as
  Node does, and stays there. After a restart every live row ends with a reason; Node resumes or reruns them.
- Not written: a teammate parked on a question or a card (`needs_input`, the "asked" reason for a wake, answers,
  continuation after a step cap), joining an identical request, failure faults and usage limits, rooms (refused with
  "Work for a room is not recorded here yet"), chief lineage level (`chief` stays false, level source `own`), `fanOut`
  and `requestBatchKey`, and the windows that end work by time (queue, stall, parked reminders).
- The words a refusal calls the asker by come from the caller (`Runtime::naming`); the default is the requester's bot id.
- The harness lets failed turns settle before completed ones within one tick, because Node's own turn awaits a reply
  check a failed turn skips; that is Node's scheduling, not a record difference.

## Merged on a27a26b6 (macOS, Rust 1.100.1)

`runtime-*`, `handoff-run*` and `bot-link*`: 363 tests, 363 pass. Clippy clean on the default, `--all-features` and `--no-default-features` sets; the `runtime_record` unit tests under pinned Node: 9 pass. Not run: Linux.
