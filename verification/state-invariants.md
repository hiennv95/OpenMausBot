# State-machine invariants of the Rust backend

Three state machines carry the data-loss risk: the workspace lease, turn settlement with durable
Stop, and queued-send receipts. Pinned Node `0674580` is the oracle.

## How to run

From `backend/rust`, with `OMB_VERIFY_UPSTREAM_SOURCE` pointing at a prepared upstream checkout:

```bash
cargo test --locked --test lease_model
```

```bash
cargo test --locked --features contract-fixture --bin omb-backend model_tests
```

```bash
cargo test --locked --features contract-fixture smt -- --include-ignored
```

```bash
cargo build --release --locked --features contract-fixture --target-dir target/contract-fixture && node --test --test-concurrency=1 tests/differential/state-sequences.test.mjs
```

SMT theorems, from `verification/formal/smt` (every answer is `unsat` unless the line says `expect sat`):

```bash
for m in lease_claim lease_delegation settlement; do cat $m.smt2 ${m}_theorems.smt2 | z3 -in; done
```

`OMB_MODEL_SEQUENCES=N` sets the number of random sequences; a failure is shrunk and printed
(the HTTP differential is not shrunk automatically). The `smt` tests need `z3` on `PATH` and are
ignored by default.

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
| L6 | A delegated child refuses a dead predecessor's record | Linux: **proved**. macOS: **counterexample** (K1) |

## Turn settlement and durable Stop

Storage-level model: send, retry, reply, permission card, complete, fail, fail before start, Stop,
runner exit, settle, second settle, crash.

| # | Invariant | Status |
|---|---|---|
| T1 | A thread is one chain: one leaf, no row leaves the branch, vanishes or moves | tested, 3000 sequences. Was **violated** (C1), fixed |
| T2 | The person's message is stored once, unchanged; a retry returns the same row | tested, 3000 |
| T3 | A turn settles at most once: one digest, one stop row, at most one terminal reply | tested, 3000 |
| T4 | A settled turn that replied has exactly one terminal reply | tested, 3000. Was **violated** (C3), fixed |
| T5 | A persisted Stop intent disappears only by settling its turn | tested, 3000. Was **violated** (C2), fixed |
| T6 | Every Stop the live turn accepted can be recovered after a restart | **proved** (`settlement`); false before the C2 fix |
| T7 | Recovery settles nothing the live turn could not; a settled turn is not eligible again | **proved** (`settlement`) |
| T8 | A thread with an unsettled Stop takes no new turn | tested, 3000 (see K2) |

## Queued-send receipts

Model: enqueue, direct steer, claim, finish steer (sent or refused), cancel, drain (run or refuse),
reply, settle, crash with restart recovery.

| # | Invariant | Status |
|---|---|---|
| Q1 | An accepted `sendId` is in exactly one of pending, claimed, started, delivered, cancelled | tested, 3000 |
| Q2 | It becomes at most one conversation row, also across restart recovery | tested, 3000 |
| Q3 | The receipt answered to a retry agrees with that state | tested, 3000 |
| Q4 | A cancelled send never reaches the conversation | tested, 3000 |
| Q5 | A started turn can always settle | **counterexample** (O1) |

## Node equivalence and switchback

| # | Invariant | Status |
|---|---|---|
| N1 | After each send, retry, Stop, engine death, card, restart and switch, stored rows match Node's | tested, 30 HTTP sequences of 9 operations, plus 3 pinned regressions |
| N2 | Node reopens what Rust wrote and shows the same rows | same sequences |
| N3 | Rust and Node exclude and recover each other's lease | L3 |

N1 and N2 cover only what the sequences generate. They skip open-card states other than Stop and
retry, idle Stop after a failed turn, and shutdown during a turn (O2 to O4). They normalise the
failure wording (Rust publishes a fixed cause) and Node's send-time prompt header.

## Counterexamples

### Fixed

| # | Shrunk sequence | Root cause | Guard |
|---|---|---|---|
| C1 | send, card, fail | The failure row hung off the request, so the reply and card left the branch | `model_tests`, differential "fail after a permission card" |
| C2 | send, card, Stop, runner exit, restart, send | Stop recovery did not accept a card as the newest row and deleted the intent | `model_tests`, `settlement` theorem |
| C3 | send, reply, card, Stop or fail | The reply behind the card was not marked terminal, unlike Node | `model_tests`, differential "stop/fail after a permission card" |

C2 and C3 live in `contract-fixture` code.

### Open

| # | Shrunk sequence | What happens |
|---|---|---|
| O1 | send, enqueue, steer (accepted), settle | With no reply after the steered row, `settle_turn` fails with "lost live reply ownership"; the turn stays pending until restart. Shown at the storage level; live reachability not established. Pinned in the queue model. |
| O2 | send, card, then engine dies, finishes, or asks again | The ask is awaited inside the engine loop, so Rust sees none of these. Node does. `todo` tests in the differential. |
| O3 | send, engine dies, Stop | Node marks the pending request cancelled; Rust does not. `todo`. |
| O4 | send, shutdown, switch to Node | Node resumes a turn it cut off itself, not one Rust cut off. `todo`. |

### Known limits

- **K1** (also finding 4 in `formal/RESULTS.md`): macOS records carry no process start time, so a
  child can accept a dead predecessor's record at a reused pid. z3 produces the witness.
- **K2**: a crash between the Stop intent and the confirmed runner exit leaves the thread refusing
  both Stop recovery and new turns. This is deliberate (the runner may still be alive), but nothing
  clears it.

## Not covered

- Crashes are simulated between committed transactions. Atomicity inside one transaction is
  SQLite's; nothing here kills a process mid-commit.
- The HTTP differential restarts only idle servers, and has no queue or steering operations.
- The delegated-child protocol is covered by the TLA+ model and existing tests, not by the random
  lease sequences.
- The lease conformance tests exercise the macOS branches only.

## Injected defects

Each was applied alone and caught.

| Machine | Defect | Caught by |
|---|---|---|
| Lease | retire a stale record without proving its owner dead | lease model, one step |
| Turn | Stop recovery ignores permission cards | turn model |
| Turn | an answered request stays pending | turn model, two steps |
| Queue | restart recovery writes a row that already exists | queue model, three steps |
