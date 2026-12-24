# Several teammates, chains and limits of a bot-to-bot hand-off (`coordinate_bots`), pinned Node v0.1.213 against Rust

Each slice is a test that drives pinned Node and Rust the same way on data formats 2 and 3, with the fake engine, and compares
the coordinator's record (`assignments`, `assignment_events`, `inbox`), every conversation the hand-off touched, the bots'
tasks and the prompts the engines received. Waits are on observable conditions; there are no sleeps. Logs in this folder are
scrubbed of home paths, temp folders and host names.

## Slice 1: two teammates in one call, two calls in one turn, B handing on to C, a chain past the depth limit

`backend/rust/tests/differential/coordinate-many.test.mjs` (rig: `coordinate-many-rig.mjs`, on `coordinate-edge-rig.mjs`).

| scene | proves |
| --- | --- |
| one call naming two teammates | both rows carry the call's `fanOut`, both ran, the asker was woken once; the two do not count as two requests against the budget |
| two calls in one turn, one teammate each | no `fanOut` on either row; both ran and the asker was woken |
| B hands on to C | all three rows done; B's wake turn repeating its hand-off is refused in Node's words and counted as a failed call in B's evidence |
| a chain of six bots | the fifth hand-off is refused at depth 4 in Node's words; the sixth bot is never asked |

Logs: `s1-red.log` (the tree before the change: 0 of 8), `s1-defect.log` (one planted defect, `fanOut` no longer written for a
call naming several teammates: the two "one call to two teammates" tests fail, 6 pass; reverted), `s1-green.log` (8 of 8),
`s1-affected.log` (the 18 hand-off files: 206 of 206).

### Masked or relaxed, and why (every one)

- Inbox of the asker, in the "two teammates" and "two calls" scenes: compared as a set, with the item's own id (numbered by when
  it was written) masked. Teammates that run at once settle in either order on pinned Node.
- Position of each teammate's "X replied" row in the conversation of the bot that asked: all result rows are moved, in a fixed
  order, to just before the "Resumed with…" row. Pinned Node writes the row as soon as the teammate's row ends, which may be while
  the asker's turn still runs; Rust starts a teammate once the asker's turn ended, so the row always comes after.
- The state word (`available` / `working right now`) of each teammate in a prompt's LIVE TEAMMATES block, and with it the order of
  those lines (running before idle): the same cause; Node shows the asker as working while its teammate starts.
- Prompts are compared from the "Current time…" line on (what the person or the coordinator said to the engine), after the masks
  `coordinate-rig.mjs` already had (`KNOWN`). **The system-reminder note before that line is not compared.** See "Not done".
- Tool rows of `coordinate_bots`: `spoken`, `input`, `ok`, `output`, `fullResult` are dropped (Rust's engine path has no hooks
  and no `spoken`); the activity and digest rows' tool counts likewise (`coordinate-rig.mjs`, already so).

### Changes in Rust

- `fanOut`: a call that names several teammates writes one id on the rows (`Enqueue::fan_out`) and the runtime treats the
  rows of one call as one request against the budget (`sameCall` in Node's `admit`).
- A tool that answered with an error marks its row `ok: false` with what it answered (`Asks::tool_failed`, from the
  `tool_result` frame, `History::fail_tool`). Before, Rust counted every coordinate_bots call as ok, so the coordinator's
  evidence (`okToolCalls`, `errors`) and the prompt line "1 tool call (0 ok), 1 tool error" differed from Node's. Only the first
  line of the output equals Node's (`[`, the pretty-printed content list); Node's longer preview rules are not ported.
- A turn the coordinator starts (a teammate's turn, a wake) no longer clears or sets "unread" on its conversation, as Node's
  internal turns do not; a result that comes back to a person's request marks that conversation unread when it is reported.

## Slice 2: the request limit (64) and the turn limit

`backend/rust/tests/differential/coordinate-limits.test.mjs`. The asker's turn makes 65 `coordinate_bots` calls, one teammate each;
the teammates hold their answers until all 65 calls were made (work that comes back renews the limit, and pinned Node starts a
teammate while the asker's turn still runs). The 65th call is refused in the same words on both sides, writes no row, and the
record shows the same `budget requests: 64 since last progress` event; the 64 before it run, and the asker is woken once.

Rust already refused this correctly: the test passed on the first run, so there is no red log; `s2-defect.log` is the run against a Rust
build whose request limit was set to 65 (both formats fail; reverted), `s2-green.log` the run on the final source (2 of 2).

Masked, as in slice 1: the inbox as a set; the result rows' place; the LIVE TEAMMATES block of every prompt is replaced by `<roster>`
(sixty-five lines whose state words differ for the reason given in slice 1).

**The turn limits are not compared side by side at the server's own limits, and that is recorded here.** The limit of 96 turns
without progress needs 96 running teammates, which is 24 calls (a call names at most 4 teammates). Pinned Node starts each teammate while
the asker's turn still runs and renews the count when that turn ends or any teammate completes, so how many start before the limit
bites depends on timing: a probe of 100 held teammates started 99 and ended 1 (waiting/1, running/99, failed/1). Rust starts teammates after
the asker's turn, so it cannot reproduce that count. The limits of turns (96, 300 in all for an outside request) and of wakes keep
being compared at small limits in `runtime-coordinator.test.mjs` and `runtime-wake.test.mjs`.

## Slice 3: a teammate that is busy, paused, or held by a move

`coordinate-busy.test.mjs` (a teammate busy in its standing work thread; two sends in one turn to it) and `coordinate-held.test.mjs`
(a teammate paused by the person; a teammate held by a move to another team), each on data formats 2 and 3, Node against Rust, compared on the
record, every conversation, the tasks and the prompts.

**Busy (`besideBusy`).** Rust used to refuse a hand-off to a teammate that was busy in its standing thread. It now does what Node does: the
teammate's standing thread is used when it is idle; when it is busy a thread of the same asker that is idle is used; otherwise a new thread
`@asker · work` opens, and a second send in the same turn shares that new thread. A thread that holds work this turn (or direct work still
outstanding) is kept first. The held teammate's row gets Node's words "waiting for an earlier turn in that thread to finish". The
main-chat line "X asked me: title" folds into "X asked me N times: title" (`askedBy.count`, `threadIds`, at most 50) as Node's does, and a person's
message into a work thread that closed itself on its result reopens it (archive and `closedBy` cleared).

**Paused.** Node refuses the send itself, in `botHolds.handoff` words; Rust now refuses it in the same words, writing no row. For Rust the
fixture writes `paused-bots.json`; for Node it calls `POST /api/paused`.

**Held by a move.** Node records the hand-off, writes the request line in the teammate's thread, and fails the teammate's turn as it starts
(`Error: <name> is moving to Acme. …`, no evidence). Rust now does the same (`Coordinator::start_child` writes the request line and settles the row
without evidence) and no longer closes the work thread of a failed result.

Masked: for the held-by-move scene the count of `wakes` in the asker's budget (Node's asker still ends its turn after the teammate failed at start, so it counts
none; Rust starts the teammate after that turn). Nothing else; `coordinate-many-rig.mjs` `wakesMasked` documents it.

Logs: `s3-busy-red.log` (Rust refused the send), `s3-busy-defect.log` (a build that ignores the busy standing thread fails 4 of 4),
`s3-held-red.log`, `s3-held-green.log`, `s3-affected.log` (the whole neighbouring set, which includes both busy tests, the green run).

Not done / differences:
- Rust has no thread-capacity limit as Node has; when three of the teammate's threads are busy Rust refuses with "not ported … limit of parallel
  threads", writing nothing.
- Node's `keeps` rule (a thread holding work delegated this turn is kept) cannot be told apart from the standing thread in Rust's
  start-after-the-turn timing: a build without it passed the busy tests. It is ported but not proven by a test.
- A busy teammate cannot be addressed while another message is being prepared: Rust's `PreparedTurn::revalidate` fails a turn whose roster changed
  during preparation ("configuration changed during preparation"). It existed before this work; the tests wait for the turn to be prompted before the next message.

Neighbouring set after slice 3 (`s3-affected.log`): 425 tests, 411 pass, 9 fail; all nine are in `conversation-writes` and `task-writes` (rooms, desktop
main conversation, owned SQLite snapshot, one SSE stream under load). `s3-baseline-failures.log` runs them on a binary built from the tree before this
work: eight fail there too (the ninth, "long streamed reply", failed once under load, passes alone twice and on the baseline). The final-gate run in the last section says
whether the contract-fixture build changes the eight.

## Slice 4: rework after done, failed and stopped; a thread archived on its result, a thread the person archived

`coordinate-rework.test.mjs`, five scenes on data formats 2 and 3, Node against Rust: rework=true after the first request was done, failed
and stopped by the person (the same message is sent again and runs again, in the same work thread); a new request after the work thread closed itself
on its result (the thread is used again and opens again); a new request after the person archived the work thread (a new thread opens).

Rust's red: a work thread that was closed was refused "not ported … was closed" (`s4-red.log` is that run: the scene timed out waiting for the
second row; the refusal is in the asker's conversation). Now a thread that went to the archive on its result is used again and reopened, as
in Node's `reopenHandedThread`; one the person archived is skipped (Node's `workThread` does not return it). Planted defect: rework sent to the
record as false: all 6 rework scenes fail (`s4-defect.log`).

Found by these scenes and fixed:
- On data format 3 a later edit of a task (the person archives it) rebuilt it from a copy that did not have what the coordinator had put on it (`closedBy`,
  `handoff`), so the thread lost its "closed by" and its hand-off state. `StoredBots::set_task_fields` keeps that copy in step.
- The evidence a bot's turn leaves (tool calls, errors) no longer counts the teammate's result row written into its conversation: Rust sometimes wrote the
  result before reading the evidence, which showed a failed teammate as an error of the asker's own turn.

Masked (all in `coordinate-many-rig.mjs`, each documented there): the asker's count of wakes in the scenes where a teammate failed or was stopped;
for the retried turn after a failure, the replay of the thread's earlier request and the one sentence of the assignment note that tells it how to ask the person.

**Differences left, recorded:**
- A teammate whose turn fails in the engine (a result with `is_error`) is shown in Node with the engine's own words ("No conversation found…") and the
  sentence "No tool calls were seen before it stopped."; Rust says "Claude turn failed.". The failed scene therefore fails the teammate by holding it for a
  move (both servers word that the same way) and not by the engine. Making the engine failure equal is not done.
- A turn that retries a thread whose first turn failed gets the earlier lines again: Node quotes the request as it was delivered, Rust gives the row's text (masked above).
- The scenes failed unmasked, on pinned Node's side, in about one run in forty (a root's budget differing); not found, not masked beyond the wake count.

`s4-affected.log`: 226 tests, 224 pass; the two failures are `coordinate-limits` timing out at its 60 second wait (65 teammates; the test then took 68 seconds
alone, `s4-limits-alone.log` passes); its waits are now 240 seconds.

## Slice 5: assignment_status that waits and settles

`coordinate-status.test.mjs`, four scenes on data formats 2 and 3, Node against Rust. The asker hands work to a teammate that holds; the person then writes
into another conversation of the asker's, whose engine calls `assignment_status` for that hand-off through the engine's own tool server (a hand-off may be read
from any conversation of the bot that sent it); the call has `wait_ms`. The teammate then **finishes** (done), is **stopped** by the person, **has failed** already
(held by a move: failed at once), or **keeps working** until the wait runs out (timed out, 3 seconds). The tool's own answer is compared word for word (ids and times
masked) and so are the record, conversations, tasks and prompts. 8 of 8 pass at the first run: Rust already waited and answered as Node does, so there is no red log.
Planted defect (the deadline made now): the done and the timed-out scenes fail on both formats, the stopped and failed scenes still pass (`s5-defect.log`).
Green: `s5-green.log`.

Not proven: that the call is already waiting when the teammate ends in the done and stopped scenes. Rust shows a tool call in the conversation only when it
answers, so nothing outside shows the call has started, and a pause would be a sleep. The timed-out scene proves the wait itself (the answer arrives after the wait, the
teammate still running; `waited >= 3000` on both). Masked: only the asker's wake count (`wakesMasked`, as in slices 3 and 4). The memory-recall block that Node puts before a message
that shares words with earlier conversations is not in Rust's prompts; the check message therefore shares no words with them.

`engineOf(place, bot, { newest: true })` and `place.releaseApart()` (one bot's held calls end on their own file) are new in the rigs.

## Slice 6: a second write that fails, a kill -9 between two writes

`coordinate-faults.test.mjs`, Rust only, formats 2 and 3 (pinned Node writes the teammate's thread first and the row second, so a failed write leaves no row there; the order differs
on purpose and is not compared). The conversation database refuses, through a trigger, the line that is written after the row: first the teammate's request line (the second write of
the teammate's turn), then the result line in the asker's conversation. Checked: the row ends in a terminal state (`failed` for the first, `completed` for the second), the asker is
told or woken, no conversation is left working. Without the fault the same checks fail (`s6-defect.log`, 0 of 4), with it they pass (`s6-green.log`, 4 of 4).

Audit of every place where a row is written before a second write (in `coordinator_wake`): thread creation after the row (a failure ends the row `interrupted`, "The recipient no longer exists"),
the teammate's turn start (a refusal or failure ends it `failed`), the settle and report after a turn (the row is ended first, the reported line second, a failed
line is logged and does not hold the asker). A kill -9 at any of these leaves rows that the next start ends with the restart reason (`coordinate-restart.test.mjs`: queued and running, SIGKILL and SIGTERM, both formats, 4 of 4 each, in the
final run below); the start also ends rows whose conversation is gone (`coordinate-gone.test.mjs`).

Not done: a kill -9 exactly between the row and the thread creation cannot be placed from outside, so that window is argued from the audit and not tested; a deleted work thread cannot be made in Rust
(no route), so the "row whose thread is missing" state is not built by a test.

## Final run on the last tree

Builds: default release (`--bins --examples`), `--features contract-fixture` release (for `OMB_RUST_CONTRACT_BIN`).

- `final-node.log`: `coordinate-*`, `coordinator-*`, `handoff-*`, `runtime-*`, `agents-*`, `conversation-writes`, `task-writes`, `history` through `with-upstream.mjs`:
  449 tests, 443 pass, 1 fail, 3 skipped, 2 todo. With the contract-fixture binary the eight `conversation-writes`/`task-writes` tests that failed in slice 3's run without it pass.
  The one failure is `a new request goes to the work thread that closed itself on its result, and opens it again, on format 2`: the second request's root row differed
  in this run; the same test passed 14 of 14 times run alone straight afterwards and passed in the runs before, so it is an intermittent difference under load whose cause was not found.
- `final-cargo.log`: `cargo test --locked --all-features` through `with-upstream.mjs`: all suites ok, exit 0.
- `final-clippy.log`: `cargo clippy --locked --all-targets -D warnings` with default, `--all-features` and `--no-default-features`: no warnings. `cargo fmt --check` clean.
  `oxlint --deny-warnings backend/rust/tests/differential`: clean.

## What is not done

- Slice 1's launch notes: the pre-`<clock>` part of the first prompts (the "changed since this session started" wording on later turns, the computer paragraphs, the coordination
  instructions and consent rule, the team availability wording, the thread-notes paragraph, the skill block) is not compared; only what follows is.
- The turn limits (96 turns without progress, 300 for an outside request) at the server's own limits (slice 2).
- Node's `keeps` rule of `besideBusy`, as a tested behaviour (slice 3); the thread-capacity limit (three busy threads: refused in words, nothing written).
- A turn that fails in the engine (error result) is worded differently from Node (slice 4).
- That `assignment_status` is already waiting when the teammate ends, in the done and stopped scenes (slice 5).
- A kill -9 exactly between the row and the thread creation, and the state "row whose thread was deleted" (slice 6).
- A second message sent while a first is still in preparation can fail the first turn with "configuration changed during preparation" (`PreparedTurn::revalidate`): found, not fixed.
- Rust still starts the teammate only after the asker's turn ends and does not resume turns cut by a restart, as asked.

## Added in review: the one failure of the final run

`final-node.log` has one failure, "a new request goes to the work thread that closed itself on its result", format 2: pinned Node's
second root row said `"wakes":0`, Rust's `"wakes":1`, and nothing else differed. Node starts a teammate while the asker's turn still
ends, so a teammate that is fast enough has already ended and Node counts no wake; Rust starts it after that turn. The comparison now
takes a lower count on Node's side as equal; a lower count on Rust's side still fails.

## Found in review: a turn that did not start

Under load, "two sends in one turn to a teammate busy in its standing thread share the new thread" failed: a teammate ended with
"Could not start Claude." The check just before the engine starts compared the whole stored bot, and another thread of the same bot
had become unread (`unread: false -> true`). Read marks and message times no longer count; rights, model and folder still do
(`what_other_messages_note_keeps_the_launch_roster_and_a_changed_right_does_not`). Before the fix it failed 1 of 12 runs, three at a time.

"Rework after the person stopped the teammate" also failed once: stopped at once, pinned Node replayed the whole conversation in the next
prompt. The test now stops the teammate once its tool call is in the conversation.
