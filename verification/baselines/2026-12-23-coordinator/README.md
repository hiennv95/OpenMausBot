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

# Commit 1: the wake turn (`coordinate_bots` is still refused)

A row `resume` is taken: its asker's turn starts in the asker's own conversation, what it was told is marked delivered,
and the row is settled when the turn ends. Nothing creates such a row yet through the tool, so the tool stays refused.

## What is compared

- `runtime-wake.test.mjs`, at the record: 13 named scenarios (woken; woken once all teammates are back; the wake turn
  fails; held, then ends; the asker hands out more while woken; the person stops the conversation during the wake; the
  route closes before the wake; result withheld when the teammate's route closed; outside request within and over its
  turn budget; a notice, a poll and a consult; a teammate hands on and the middle bot is woken), a generated run
  (120 sequences, seed 20261223, `OMB_SEED` and `OMB_SEQUENCES`, at least one wake taken: 16 in the committed seed),
  and the words of `composeReport`, `composeResume` and `escapeNotes` against pinned Node (about 100 cases, the Rust
  `envelope` example). Rows, events, inbox and results are equal.
- The same file, at the server, on data formats 2 and 3: runtime.db seeded by Node's own `RuntimeCoordinator` (an asker
  that handed work to a teammate that has answered, never woken), then pinned Node and the Rust server each started
  on it with the fake engine. Compared: the `runtime.db` rows after the wake, the messages of the asker's thread, the
  SSE frames, and the prompt the engine received (`prompts.jsonl`).
- `wake-red.log`: the record scenarios against the writer before the change: 13 of 15 fail (the two passing are the
  notice and the poll, which wake nothing). The server test was written after the code, so it has no red run;
  `wake-defect.log` is the proof it can fail.
- `wake-defect.log`: the line "Resumed with {who} results, reviewing" was changed to "Resumed by"; both server tests
  fail with that line in the diff. Reverted.
- `wake-all.log`: runtime-record, runtime-coordinator, handoff-run, -edges, -files, -stop and runtime-wake: 141 pass.
  `cargo test --lib` with pinned Node: 284 pass (one old unit test asserted that Rust never takes a turn; it now holds
  the row with `tick_for` and says so).

## Differences from Node (the test lists each one and asserts it is exactly this)

- Node patches the reply as `turnTerminal` once, then again with `turnSucceeded`; Rust patches once. The activity line
  "Resumed with … results, reviewing" is in both conversations, but Rust's frame for it is not compared in order.
- The engine prompt: Rust's system reminder says the bot may choose a computer with `select_computer` where Node says
  no computer is mounted; Node has a "mentions" part naming the teammate; in a format 3 place Node adds the
  phone-harness skill. Those three are replaced by a marker on each side before comparing; the rest is equal, clock
  included once the minute is masked.
- Not done: the push notification "delegation-settled" and `reviewAnswerThreads`; the wake line is English only;
  `composeResume` words for questions, faults, usage limits and answers (Rust never writes those rows).
- The person stopping the wake turn ends the row `failed` "Coordinated work was stopped"; Node's wording and the
  other stop edges are commit 3.
- Rust's request row for the turn is the activity line itself (role bot, kind activity, `requestPending` while it
  runs), because its dispatcher needs a stored request row; Node keeps no row. The teammate's words are only in the
  engine's prompt. Rows flagged `requestPending` are read by the stop and history code without asking for role "user".
- A restart ends what was running (below); Node resumes it.

# Commit 1b: the wake text stays out of the conversation, restart, one record

- The wake text is never stored. `runtime-wake.test.mjs` (server level, formats 2 and 3) now asserts, on both servers: the
  messages route, the snapshot, the SSE frames, search, a fork of the thread and the prompt of a *later* turn
  hold no user row and not one word of the report. `wake-text-defect.log`: the coordinator was made to store the text
  again; both tests fail. The earlier version of the test (which asserted the stored row) is the red for this change.
- `coordinator-restart.test.mjs` (Rust only, formats 2 and 3; Node resumes such work): a root waiting on a child that
  was running when the process was killed, and an outside place's work running, are seeded with Node's coordinator.
  After start the waiting root and its running child end `failed`/`interrupted`, each conversation shows
  "error: OpenMausBot closed before this work finished, and it does not pick it up again.", and the outside work is
  untouched. `restart-defect.log`: the outside-work filter was removed; both tests fail. Not tested: the case where
  the store cannot be read when a woken turn starts (the row now ends with a reason; no way to produce it from outside).
- One record: `Runs` and `Coordinator` use the same `Runtime` (`history/records.rs`), so stops and holds are one memory
  and a tick is one writer. `records.rs` has a unit test of the checks (`The addressed agent no longer exists`,
  `Destination bot task no longer exists`, `Source membership or task was removed`; outside work is not judged).
- `wake-restart-all.log`: runtime-record, runtime-coordinator, handoff-run, -edges, -files, -stop, runtime-wake and
  coordinator-restart: 143 pass. `cargo test --lib` with pinned Node: 284 pass.

# Commit 2a: the input of `coordinate_bots` (the tool still refuses)

`harness_mcp/coordinate.rs` (a pure module; `agents_call::call` does not call it yet, so the tool still answers that it
is not ported):

- `bridge_body`: what the tool process checks before it posts (pinned `server/drivers/agents-call.ts`): blank arguments
  left out, both spellings of the ids, the group and `done_when`, the bounds of the catalog, the "takes snake_case
  arguments" words with the keys received, and the body it posts.
- `route_call`: the route's reading of that body (the zod schema of `/api/internal/coordinate-bots`), with the specific
  "is over its N-character limit" words when length is the only fault and the general words otherwise.
- `api_answer` and `result_message`: `apiAnswer` and `coordinateResultMessage`.

`coordinate-input.test.mjs` (3 tests, no server): 1500 generated argument sets go through pinned Node's own `callTool`
with a stub harness (body posted, or the words it answered), 2500+ generated bodies go through the route's schema as
the route declares it (zod 4.6.7, with `coordinateTooLong` and `fitsOnOneLine` imported from the pinned server), and the
answers and result messages for every reply mode are compared. All equal. The route's schema is copied into the test,
since the route lives inside `index.ts`; commit 2b compares the real route.
`input-defect.log`: string length counted in UTF-16 units instead of code points (the mistake the first run of the test
found); the route test fails. The fuzz target `coordinate_input` is added and type-checks (`cargo check --offline` in
`fuzz/`); no fuzzer is installed here (no `cargo-fuzz`, no nightly), so it has not been run. `coordinate.rs` has a unit
test that runs the target's checks on 20000 mutated inputs.
`input-all.log`: this test with runtime-record, runtime-coordinator, handoff-run (4 files), runtime-wake and
coordinator-restart: 146 pass.

# Commit 2b: the route `POST /api/internal/coordinate-bots` (the tool still refuses)

The route is bound to the calling turn's own capability and refuses, in Node's words and order, everything Node refuses
before it writes anything: no token / forged token (401), a hooks token (403), the desktop owner's header or token (401),
a body or query naming another bot or conversation (403), another turn's token, an ended turn's token (401), an
invalid body (400), the calling conversation or bot gone, `consult` with `reply: none`, an unknown room, a name that
matches nobody, two bots or more with a name, an id prefix, a bot named twice, a hidden bot, yourself, and the
department wall (closed, through Chiefs, through the coordinator). `harness_mcp/{reach,handoff}.rs` hold the reach
rules (`resolveTeammate`, `roomHandoffProblem` for a direct hand-off, `department-wall.ts` words); the backend side
(`workspace/harness_handoffs.rs`) answers the questions about the calling conversation and rooms. A call that passes
every check still answers 409 "not ported to the Rust backend: coordinate_bots": nothing is written.

`coordinate-route.test.mjs` (4 tests, pinned Node and Rust side by side, a turn held open, 12 + 10 + 13 + 3x7 answers
compared whole): wrong caller and body, ended and other turns, teammate resolution and refusals, department walls.
`route-defect.log`: the route without its identity check on the body; 2 of the 4 tests fail. (Removing the route's own
"turn ended" check is not caught: the capability lookup in front of every internal route already answers 401, as in
Node; the route check stays for a turn that ends while the body is read.) The first, failing runs of this test (the
missing "Bots work together only within one place" hint, the stub-bot rule of the hint) were not kept as logs.
The tests share their rig with `agents-tools.test.mjs` through `agents-rig.mjs` (moved, not changed).

Differences from Node, all refusals in words where Node would go on:
- A call that reaches the end of the checks (Node hands the work on) answers 409 "not ported to the Rust backend:
  coordinate_bots"; (2b state; from 2c a plain bot is handed on).
- A call from or to a room: 409 "not ported ... in a room"; an unknown room is 404 as in Node, a known room Node
  refuses 403 "Destination room setup is unfinished" only for an unfinished room.
- The person's other places noted or linked (`places-elsewhere.json`, bot-link state): the whole route says it is not
  ported. Hosted/cloud places (`here` other than computer/server) are not modelled.
- A method other than POST on the route answers 501 "not ported" (Node: 404 "unknown internal endpoint"); the same for
  every route this backend has not ported.
`route-all.log`: coordinate-route, agents-tools, coordinate-input, runtime-record, runtime-coordinator, handoff-run
(4 files), runtime-wake and coordinator-restart: 169 pass. `cargo test --lib` with pinned Node: 285 pass.

## Commit 2c/2d: the hand-off runs, the asker is woken, `assignment_status`

With `OMB_CLAUDE_DISPATCH=1` a bot's running turn calls `coordinate_bots`; the work runs in the pair's standing work
thread; B's result wakes A with a new turn. `assignment_status` answers over the same route. Both tools are offered
by the turn's MCP server in this commit (the slices were finished together; the order the coordinator asked for,
2c commit then 2d commit, was not kept: 2d's code sat in the same files).

Tests (`backend/rust/tests/differential/`), pinned Node and Rust side by side, formats 2 and 3, fake engine calling the
tool over MCP:
- `runtime-envelope.test.mjs`: `composeEnvelope`, >300 generated cases. `envelope-defect.log`: defect caught.
- `coordinate-handoff.test.mjs` (4): the whole hand-off (runtime rows per assignment, inbox, messages of the three
  threads, tasks, SSE frame shapes, the prompts of both runs and of A's wake); and the tool answers over a real MCP
  stdio server (`coordinate_bots`, its duplicate, `assignment_status` with no id, unknown id, the id just handed out,
  a bad id, a bad `wait_ms`). `handoff-defect.log`: "Sent to" row `ok:false` caught. `status-defect.log`: a changed
  `assignment_status` sentence caught by the tool-answer tests (2 fail), then reverted.
- `coordinate-route.test.mjs` now asserts Rust hands a plain bot on (200, as Node) and refuses a Chief in words (409).

Refused in words, nothing written: rooms, files, `answers`, consult/notify, thread "new", rework, a closed, archived or
busy standing thread, a project cwd outside the data dir, levels other than Ask, Chiefs, other places, a calling
thread with no root row.

Differences from Node:
1. B starts after A's turn ends (Node starts it at once). Starting it during A's turn failed on format 2 ("turn
   configuration changed during preparation"). So the duplicate-send receipt says "queued" where Node says "injected /
   under way", root and child events interleave differently (compared per assignment), and the asker's live-teammates
   line says available/working by timing (masked as `<asker-state>`).
2. The Rust engine installs no hooks: tool rows lack `ok/output/spoken`, stored `input` is an object, digests show no
   tool activity. Masked for the coordinate tool rows only.
3. Node-only frames: early `turnTerminal` patch, `requestPending` user-row patch, tool-row patches (Node 3, Rust 0).
   `requestPending` is false in Rust, absent in Node.
4. Node's `ask_user` sentence and B's coordination system-reminder are absent in Rust prompts (no ask tool).
5. Task fields `lastThreadOrderAt`, `titleFromFirstMessage`, `titleMode`, `cwd` are not set.
6. `handoff` on B's task lives only in the in-memory snapshot.
7. Outward actions in turn evidence: partial port.
8. `[LIVE TEAMMATES]` recency uses the newest message time or the task's `createdAt`.
9. `assignment_status`: reachability always true; two queued-reason words; no `waitsForComputer`, slot or group-turn
   reasons.

Not done (slice 3): edges beyond those the existing tests cover: stop of A or B mid-hand-off, B paused/moved/missing/busy,
A deleted, frozen folder, two hand-offs at once, B handing on to C, depth/request/turn limits, restart and kill -9
mid-way, a hand-off just after the person stopped that work, rework, "team access changed". Each is either refused in
words or untested; none is claimed.

Checks at this commit: fmt, clippy (default, all-features, no-default-features) and oxlint clean; `cargo test --lib`
with pinned Node 285 pass / 4 ignored; coordinate-handoff 4, coordinate-route 4, runtime-wake, coordinator-restart,
runtime-*, handoff-run*, agents-tools pass; `conversation-writes.test.mjs` 96 pass, 2 fail (the two known phone tests:
"the phone receives Node's Stop label…", "a phone follows send, first text, Stop…"). A failure the root rows caused
(an extra restart notice on reopen) was fixed: recovery says nothing for a root row whose turn was running, whose own
turn already says it.
Node begins a root row for every turn; Rust also does, so `runtime.db` of a turn that hands off nothing has a row Node
also has (earlier Rust versions had none).

## Merged (macOS, Rust 1.100.1, 2026-12-24)

- Rust without Node 701 pass, 0 fail; all features with pinned Node 803 pass, 0 fail; Clippy (three sets) and oxlint clean.
- Differential group, 947 tests: 938 pass, 4 fail: `paired` and its parent, and both `coordinator-restart` tests. Recovery
  had stopped telling the asker when its own turn had ended and only waited for a teammate. Fixed: only a root row whose
  turn was running is left to that turn's notice. `coordinator-restart` 2 of 2 and the six crash and shutdown tests of
  `conversation-writes` then pass; the whole group was not run again at that commit.
- Fuzz, 60 seconds each: `cloud_send_bodies` 418,536 inputs and `coordinate_input` 438,048, no crash.
- The folder check of a hand-off compares paths by component, not by text.
