# State-machine invariants of the Rust backend

Three state machines carry the data-loss risk: the workspace lease, turn settlement with durable
Stop, and queued-send receipts. Pinned Node `0674580` is the oracle.

## How to run

From the repository root, with `OMB_VERIFY_UPSTREAM_SOURCE` pointing at a prepared upstream
checkout of the pinned commit and `z3` on `PATH` (about 30 minutes):

```bash
verification/state-invariants-run.sh
```

It runs the test suites, clippy, the models, the SMT checks, the differentials and the injected
defects, and writes raw output to `verification/logs/state-invariants-2/`; `summary.log` lists every
command with its exit status. Two steps (fmt check and the other differentials) exit 1, as recorded under "Existing failures".

`OMB_MODEL_SEQUENCES=N` sets the number of random sequences; a failure is shrunk and printed (the
HTTP differential is not shrunk automatically). The `smt` tests are ignored by default.

"Proved" means z3 proved it about an SMT encoding, under the assumptions written in the theorem
file, and an exhaustive test shows the Rust function equals that encoding on macOS. It is not a
proof about the whole protocol.

## Workspace lease

| # | Invariant | Status |
|---|---|---|
| L1 | A claimant never retires a live owner's record | **proved** (`lease_claim`), assuming unique machine and boot ids |
| L2 | An exited owner of the current boot can be retired | **proved** (`lease_claim`) |
| L3 | At most one holder, across Rust and Node | tested, 500 sequences; TLA+ model in `formal/RESULTS.md` |
| L4 | Release removes the record; a crashed owner or crashed reaper never blocks the next claim | tested, 500 sequences |
| L5 | A delegated child accepts only the recorded direct parent's capability | **proved** (`lease_delegation`) |
| L6 | A delegated child refuses a dead predecessor's record | Linux: **proved** (model only). macOS: **counterexample** (K1) |

## Turn settlement and durable Stop

Storage-level model: send, retry, reply, permission card, complete, fail, fail before start, Stop,
runner exit, settle, second settle, automatic-approval chip, crash.

| # | Invariant | Status |
|---|---|---|
| T1 | A thread is one chain: one leaf, no row leaves the branch, vanishes or moves | tested, 3000 sequences. Was **violated** (C1), fixed |
| T2 | The person's message is stored once, unchanged; a retry returns the same row | tested, 3000 |
| T3 | A turn settles at most once: one digest, one stop row, at most one terminal reply | tested, 3000 |
| T4 | A settled turn that replied has exactly one terminal reply | tested, 3000. Was **violated** (C3, C5), fixed |
| T5 | A persisted Stop intent disappears only by settling its turn | tested, 3000. Was **violated** (C2, C5), fixed |
| T6 | When `pending_turn` accepts a Stop, restart recovery accepts the same newest row | **proved** (`settlement`); false before the C2 fix. Assumes a terminal reply is never the newest row of a turn being stopped |
| T7 | Recovery settles nothing the live turn could not; a settled turn is not eligible again | **proved** (`settlement`) |
| T8 | A thread with an unsettled Stop takes no new turn | tested, 3000 (see K2) |

## Queued-send receipts

Model: enqueue, direct steer, claim, finish steer (sent or refused), cancel, drain (run or refuse),
reply, automatic-approval chip, settle, crash with restart recovery.

| # | Invariant | Status |
|---|---|---|
| Q1 | An accepted `sendId` is in exactly one of pending, claimed, started, delivered, cancelled | tested, 3000 |
| Q2 | It becomes at most one conversation row, also across restart recovery | tested, 3000 |
| Q3 | The receipt answered to a retry agrees with that state | tested, 3000 |
| Q4 | A cancelled send never reaches the conversation | tested, 3000 |
| Q5 | A started turn can always settle, with exactly one terminal reply if it replied | tested, 3000. Was **violated** (C4), fixed |

## Node equivalence and switchback

| # | Invariant | Status |
|---|---|---|
| N1 | After each send, retry, Stop, engine death, card, restart and switch, stored rows match Node's | tested, 30 HTTP sequences of 9 operations, plus 10 pinned cases (3 card, 3 chip, 4 idle Stop); see the round 2 logs for what ran |
| N2 | Node reopens what Rust wrote and shows the same rows | same sequences |
| N3 | Rust and Node exclude and recover each other's lease | L3 |

N1 and N2 cover only what the sequences generate. What the comparison drops or rewrites, and what
the generator avoids, is listed under "Normalised, skipped and loosened".

## Counterexamples

### Fixed

| # | Shrunk sequence | Root cause | Guard |
|---|---|---|---|
| C1 | send, card, fail | The failure row hung off the request, so the reply and card left the branch | `model_tests`, differential "fail after a permission card" |
| C2 | send, card, Stop, runner exit, restart, send | Stop recovery did not accept a card as the newest row and deleted the intent | `model_tests`, `settlement` theorem |
| C3 | send, reply, card, Stop or fail | The reply behind the card was not marked terminal, unlike Node | `model_tests`, differential "stop/fail after a permission card" |
| C4 | send, enqueue, steer (accepted), settle | `settle_turn` refused a steered newest row, so the turn stayed pending. `claude_turn.rs` can end this way: it reports `Completed` when a steer does not start within its grace period | `model_tests`; failing output before the fix in `logs/state-invariants/o1-failing-before-fix.log` |
| C5 | send, reply, approval chip, then finish, fail or Stop | An activity row as the newest row hid the reply: it was not marked terminal, and Stop recovery did not accept it. Node walks back to the turn's last text | `model_tests`, `settlement` theorem, differential "after an automatic approval"; `logs/state-invariants-2/activity-red.log` |
| O3 | send, engine dies, Stop | An idle Stop did not mark the thread's last request cancelled, as Node does | differential "idle Stop"; `logs/state-invariants-2/differential-red.log` |

The Claude dispatch is in the default build and runs when `OMB_CLAUDE_DISPATCH=1`, so C1, C2, C3
and C5 are reachable there. C4 needs steering, which is `contract-fixture` only.

C4 has no Node
differential: the HTTP harness has no steering. It follows Node's `markTerminalAssistantMessage`,
which marks the turn's last reply on the active branch.

### Open

| # | Shrunk sequence | What happens | Related upstream issues |
|---|---|---|---|
| O2 | send, card, then engine dies, finishes, or asks again | The ask is awaited inside the engine loop, so Rust sees none of these until the card is answered, stopped or times out. Node does. | [#6500](https://github.com/milind-soni/OpenMausBot/issues/6500), [#5013](https://github.com/milind-soni/OpenMausBot/issues/5013), [#1017](https://github.com/milind-soni/OpenMausBot/issues/1017) |
| O4 | send, shutdown, switch to Node | Node resumes a turn it cut off itself, not one Rust cut off. Resolved as a deliberate deviation: Rust settles it as interrupted. | [#8459](https://github.com/milind-soni/OpenMausBot/issues/8459), [#7631](https://github.com/milind-soni/OpenMausBot/issues/7631) |

O2 has a `todo` test; O4 is pinned by `a turn Rust cut off by shutdown is settled as interrupted and Node does not resume it` in `state-sequences.test.mjs` that runs and fails without failing the run.
O4 cause: every Node chat turn is a root assignment in its coordinator store (`beginTurn`), and
restart reconciliation reruns it. Rust has no coordinator, so this is not a local fix.

None of the issues reports these sequences; they are the closest in subject. O2 and O4 are Rust
gaps against Node, not Node defects. The one Node defect in these machines that Rust does not copy
is the lease race in `formal/RESULTS.md` finding 1; the models here do not reproduce it.

### Known limits

- **K1** (also finding 4 in `formal/RESULTS.md`): macOS records carry no process start time, so a
  child can accept a dead predecessor's record at a reused pid. z3 produces the witness. Related:
  [#1229](https://github.com/milind-soni/OpenMausBot/issues/1229) (pid reuse on Windows).
- **K2**: a crash between the Stop intent and the confirmed runner exit leaves the thread refusing
  both Stop recovery and new turns. This is deliberate (the runner may still be alive), but nothing
  clears it.

## Normalised, skipped and loosened

No existing test or assertion was changed, skipped or removed.

HTTP differential (`state-sequences.test.mjs`):

- Row, parent and request ids are compared as positions; timestamps, turn ids, `sendId` and digest
  text are dropped.
- Every `error: …` tool name is compared as `error` (Rust publishes a fixed cause).
- Node's "Current time when this message was sent" prompt header is stripped from echoed replies.
- While a card is open the generator only draws Stop or retry (O2).
- The path inside an automatic approval's tool name is dropped (`approved Read (its own files)`).
- Startup and event waits are raised (up to 180 s, test timeouts to 900 s) for a loaded machine;
  no assertion changed.
- The queue model writes no chip after an accepted steer: only the Claude dispatch writes chips,
  and it never steers.
- A turn still running at the end is finished, or stopped, before the reopen comparison (O4).
- Restart and switch happen only while idle. There are no queue or steering operations.
- On Windows the file is skipped.

Models:

- An operation that does not apply in the current state is a no-op.
- The turn model's stop-row count ignores other activity rows.
- The turn model treats runner-exit confirmation plus settlement as one step, as the dispatcher runs
  them under one lease hold; only "exit persisted, settlement failed" is separate.
- No edits or rooms, so "one leaf" is checked for linear threads only. No unkeyed sends, companion
  peers or concurrent steering batches. A steer and a queue drain never overlap.
- A crashed reaper is injected at most once per stale record.
- The delegation theorem "only the recorded parent's capability is accepted" restates the code's
  conjunction; its value is in the conformance test.

## Not covered

- Crashes are simulated between committed transactions. Atomicity inside one transaction is
  SQLite's; nothing here kills a process mid-commit.
- The delegated-child protocol is covered by the TLA+ model and existing tests, not by the random
  lease sequences.
- The lease conformance tests exercise the macOS branches only.

## Existing failures

Both reproduce at the base commit `e85d99c3` and were left alone.

- `desktop-readiness.test.mjs`: "matches Node's snapshot of a settled format-3 workspace" and
  "accepts only its allowlisted write routes" (`15-desktop-readiness-at-base.log`).
- `cargo fmt --check`: differences in `workspace_lease.rs` and `claude_dispatch/prepare.rs`.

## Injected defects

`verification/state-mutations.py` applies each alone, runs the suite and restores the source.

| Defect | Killed by |
|---|---|
| Lease: retire a stale record without proving its owner dead | `random_owner_sequences_keep_one_holder_and_stay_recoverable` |
| C1 restored | `a_permission_card_as_the_newest_row_keeps_the_turn_whole` |
| C2 restored | `a_permission_card_as_the_newest_row_keeps_the_turn_whole`, `random_turn_sequences_keep_every_message_and_settle_once` |
| C3 restored | `a_permission_card_as_the_newest_row_keeps_the_turn_whole`, `random_turn_sequences_…`, `random_queue_sequences_keep_each_send_exactly_once` |
| C4 restored | `random_queue_sequences_keep_each_send_exactly_once` |
| C5: an approval chip is not stepped over | not run (paused) |
| C5: Stop recovery ignores a chip | not run (paused) |
| O3: an idle Stop cancels nothing | not run (paused) |
| O4: shutdown does not wait for a running turn to settle | `a turn Rust cut off by shutdown is settled as interrupted and Node does not resume it` (`logs/state-invariants-2/o4-mutant.log`) |
| Settle through any steer without checking it leads back | `an_earlier_turn_cannot_settle_through_another_turns_steer` |
| An answered request stays pending | `random_turn_sequences_keep_every_message_and_settle_once` |
| Queue recovery writes a row that already exists | `random_queue_sequences_keep_each_send_exactly_once` |

In the first run the C1 mutant survived: the 150 default sequences never draw it (first hit at seed
278 of 3000). The pinned sequences were added for that.

## Round 2 status (paused before completion)

Done and logged under `verification/logs/state-invariants-2/`:

- Model tests, 3000 sequences, with chip operations: 6 passed (`activity-green.log`); before the
  fix 3 failed (`activity-red.log`). z3 on both SMT files: 4 unsat, non-vacuity sat.
- Clippy `-D warnings`, default and `contract-fixture`: clean (`clippy.log`, `clippy-contract.log`).
- Differential against the old contract binary (`differential-red.log`): the two "fail/stop after an
  automatic approval" cases and the two idle-Stop-after-failure cases fail on assertions (Rust leaves
  the reply unmarked, the request uncancelled). The other three timed out starting the first send.
- Differential against the rebuilt binary (`differential-green.log`): "stop after an automatic
  approval", "idle Stop after a failed turn", "a second idle Stop", "idle Stop after a finished turn"
  pass. Three cases (fail/finish after an automatic approval, idle Stop after a restart) have **not**
  passed: they timed out, and in the probe (`differential-restart-probe.log`) Rust answered
  "Could not start Claude." (the CLI version probe, under machine load about 50). No assertion
  failed in them.

Not run: the injected-defect run for the two chip defects and for O3, the full runner, and O4.

Pinned Node on idle Stop after a finished turn: the pinned case passes, so Rust matches Node there.

O4 is not started. Node resumes a cut turn because each chat turn is a root assignment in its
coordinator store (`beginTurn`, `index.ts` around line 7603), which restart reconciliation reruns
(`runtime/runtime.ts` around line 120). Rust has no coordinator. Options: write the same assignment
rows from Rust, or have Rust settle a shutdown-cut turn as failed with Node's restart notice so Node
does not wait on it. Either is a design decision, not a small fix.

## O4 (round 3)

On SIGTERM Rust now settles a running turn as failed with Node's restart notice (`error: turn
interrupted — OpenMausBot restarted`, `nameCode` `chat.notice.restartInterrupted`), and `main` waits
up to 8 s for running turns to settle before it exits. Before, the settlement raced the exit and the
turn stayed pending (`logs/state-invariants-2/o4-red.log`). The differential test compares Node's
`fail` result with what pinned Node reads from the Rust-written data, checks the notice text, that
no "Resuming after a restart" row appears, and that a new send then completes on Node. It ran on the
dev-profile binary (`OMB_RUST_CONTRACT_BIN`): `o4-green.log`; the injected defect fails it:
`o4-mutant.log`. Clippy `-D warnings`, default and `contract-fixture`: clean (`o4-clippy*.log`).
Not run: the model tests and the rest of the differential after this change.

## Round 4: registry key order and bot-level unread

`bots.json` keeps the order of its keys, as Node writes it: `serde_json`'s `preserve_order` with
`shift_remove` for removals, and the bot's `unread` recomputed from its tasks after each inline task
edit (Node's `taskCountsAsBotUnread`). Cost measured on an 8 MiB roster: `Value` 32 to 72 bytes, parse
RSS 70.6 to 81.3 MiB (`logs/state-invariants-3/order-size-rss.log`). The one clippy hit
(`ReadGrant`, 240+ bytes) is fixed by boxing `SessionRead`; no lint is allowed.
Red `order-red.log`, green `order-final.log`, mutant `order-mutant.log` (dropping the `unread`
recompute fails "marking a conversation read"). The format 2 send comparison stays `todo` (registry
gap). Registry recovery (13 cases) still passes on the same binary: `recovery-after-order.log`.
