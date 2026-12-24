# Edges of a bot-to-bot hand-off (`coordinate_bots`), pinned Node v0.1.213 against Rust

Each slice is a test that drives pinned Node and Rust the same way on data formats 2 and 3, with the fake engine, and
compares the coordinator's record (`assignments`, `assignment_events`, `inbox`), every conversation the hand-off touched,
the tasks and the prompts the engines received. Waits are on observable conditions; there are no sleeps.

## Slice 1: a person stops work in the middle of a hand-off

`backend/rust/tests/differential/coordinate-stop.test.mjs` (helpers in `coordinate-rig.mjs`, `coordinate-edge-rig.mjs`).

| scenario | proves |
| --- | --- |
| stop A while B waits for a turn | both rows end cancelled ("Stopped by user", "Stopped before it started"), the asker is not woken |
| stop A after its turn ended while B runs | both end stopped, B's engine turn is cut with no "You stopped this" row (Node writes none), the root is not renewed |
| stop B's turn | B ends stopped, A is woken with that |
| a hand-off after the person stopped that teammate's work | refused with Node's words, the same and a different message, nothing written; a standing work thread is not created for a refused hand-off |

Logs: `stop-red.log` (test against the tree before the change: 0 of 8), `stop-defect.log` (one planted defect, B's turn no
longer cut when its asker is stopped: the "after its turn ended" scenario fails on both formats; reverted),
`stop-green.log` (the full affected set: 182 tests, 177 pass; the 5 failures are the `coordinate_input` and `envelope`
examples not being built, rebuilt and rerun: 22 of 22 pass).

### Masked or relaxed, and why

- Bash activity rows of a held tool call: Node writes the row when the call starts, Rust when it answers (Rust's engine path
  has no hooks).
- Root `budgets.executions` in the scenario where A is stopped after its turn ended: Node starts B at its own next tick,
  sometimes before A's turn ends, so the root is renewed first; Rust starts B after. Asserted to be 0 or 1 on Node and 1 on
  Rust, not compared.
- A scene whose stop must find B still queued is played again on Node (up to five times) when Node had already started B;
  Rust always has B queued then. Only Node's runs are replayed, and the replayed run is compared in full.

### Changes in Rust

A stop of a conversation now ends what it asked of teammates in the record and cuts their running turns
(`Coordinator::stopping`, `Dispatch::on_stopping`/`cut`, `LiveOutcome::Cut`); a refused hand-off no longer leaves an empty work thread
(`Records::with_planned`); the restart sweep no longer ends this process's own plain-turn rows.

## Slice 2: kill -9 and a clean restart in the middle of a hand-off

`backend/rust/tests/differential/coordinate-restart.test.mjs`, Rust only, formats 2 and 3: pinned Node resumes such work and
Rust deliberately does not, so the rows and words are checked against what the pinned coordinator writes
(`coordinator-restart.test.mjs` already pins those words).

| stage | how | proves |
| --- | --- | --- |
| the teammate is queued behind the asker's running turn | SIGKILL, SIGTERM | both rows end `failed`/`interrupted` with the reason, each conversation shows it once, no engine turn is started again, no conversation is left working |
| the teammate is running, the asker waits | SIGKILL, SIGTERM | the same |
| the teammate answered, the asker not yet woken (a record written by pinned Node's own coordinator) | start, then SIGKILL | the asker is woken once with the results, its row completes with nothing said about a restart, and a later kill -9 does not wake it again |

`restart-red.log` (tree before the change: 2 pass, 8 fail), `restart-defect.log` (the asker's own running turn exempted
from the reason again: 6 pass, 4 fail; reverted), `restart-green.log` (the full affected set, 15 files: 192 of 192).

### What was wrong, what changed

- A restart on a workspace with a non-empty `handoff-lines.json` was refused ("tracked hand-offs whose status Node reads
  from its coordinator"), and Rust writes that file itself for every live hand-off, so a kill -9 while a teammate
  worked made the next start fail. The refusal is gone; the lines are read at recovery and settled against the record
  (`Coordinator::load_lines`), which shows "failed" with the reason on the asker's "Sent to" row and the teammate's thread.
- An asker whose own turn was cut by a kill -9 with a hand-off queued said nothing in its conversation (the clean
  shutdown writes "turn interrupted — OpenMausBot restarted"; a kill -9 cannot). Recovery now says the reason there too. After a
  clean shutdown that conversation therefore shows both lines.

### Not covered

- A kill in the instant between the hand-off row being recorded and the teammate's standing conversation being created:
  the reason has no conversation to be written in. The test waits for the conversation to exist.
- The asker's wake turn killed while it runs (not between "answered" and "woken"): that is a cut turn, handled as before.
- The "answered but not yet woken" stage is a record written by Node's coordinator and opened by Rust, not a kill at that
  instant: the window between the teammate's row settling and the wake turn starting is too short to hit from outside.

## Slice 3: the teammate or the asker is deleted

`backend/rust/tests/differential/coordinate-gone.test.mjs`, pinned Node against Rust, formats 2 and 3: the teammate is deleted
before the asker's `coordinate_bots`, and the asker is deleted while its turn runs. Answers, record, conversations and tasks
are compared; no turn is started.

`gone-red.log` (tree before the change: 2 pass, 2 fail: Node ends the asker's row `cancelled`/`stopped` with "The bot's
work was stopped by the server", Rust left it `failed`/`refused`), `gone-defect.log` (the deletion no longer ends the
bot's hand-offs: 2 of 4 fail again; reverted), `gone-green.log` (the full affected set, 16 files: 196 of 196).

Change in Rust: deleting a bot now stops what its conversations asked of teammates and what teammates asked of it, with Node's
words (`Dispatch::stop_bot` takes the bot's threads and runs the stop hook with the cause), as pinned Node's
`interruptDirectThread(…, SYSTEM_STOP.bot)` does.

`gone-neighbours.log`: task-writes, history, bot-move-states, conversation-writes, desktop-readiness and
companion-revoke-reconnect with a `--features contract-fixture` build: 228 pass, 5 fail. The 5 are not hand-off tests:
two phone tests (404 on `/api/companion/pairing`) and three format-2 task-write tests ("task writes require workspace
format 3") fail at start or at the pairing route with the contract build I made. I did not build the tree before my changes
to show they fail there too, so these 5 are unverified, not shown unrelated.

### Not done in slice 3 (stated plainly)

- B paused, B moved, B busy, and the frozen folder (`moved.json`) have no test. A freeze is refused while any bot works
  (409 "A bot is still working.", the same words on both servers in the run that compared them), so no hand-off can be in
  flight when a place is frozen; a frozen place refuses `/api/internal/*` writes (`move-freeze.test.mjs`, which this slice
  did not touch).
- B busy stays as it was: Rust refuses `coordinate_bots` to a teammate whose standing work thread is running with
  "not ported to the Rust backend: …work thread that is busy", writing nothing. Node sends beside the busy one
  (`besideBusy`, a second work thread chosen by capacity and by what the asker's turn already holds). Not ported.
- A deleted after its turn ended while the teammate runs: the same stop path as slice 1 with another cause, not compared
  separately.

## Slices 4, 5 and 6: not started

Two hand-offs at once, B handing on to C, depth/request/turn limits; a real `assignment_status` wait that settles; rework
and a closed or archived work thread. Rust still refuses a hand-off to a closed or archived standing thread, a rework, a
thread other than the standing one, a consult or a notice, answers, and files, in words and with nothing written
(`handoff.rs`, `not_ported`). No test and no port was written for these.

## After review: one line after a clean shutdown, and a teammate that hands on

Merged `rust/s01-a-clean-build` first (the review's two fixes: a hand-off whose conversation cannot be made ends
`interrupted`, and startup refuses non-empty `handoff-lines.json` when bots do not run).

### Shutdown: one line, like Node

Pinned Node shows a restarted conversation one notice, "turn interrupted — OpenMausBot restarted", and then runs the turn
again. Rust writes that notice at a clean shutdown and used to add its own "closed before this work finished" line to the
same conversation. Recovery now says nothing where the shutdown notice is already under the request, and says its reason
where there is none (kill -9, and a row that was not running). `coordinate-restart.test.mjs` asserts the exact list of
error lines of the asker's and the teammate's conversation for every stage and kill: 10 of 10.

### A teammate that handed on and is woken (found while writing slice 4)

The wake turn of a teammate that had itself handed on failed ("Could not start Claude.", row `failed`/`provider_error`),
because the replay of its work thread refused the opening hand-off request row (a text row with `roomRequest` and `from`).
That row now reads as what was said there. `coordinate-chain.test.mjs` (Rust only, formats 2 and 3): B hands on to C, all
three rows end done, no conversation shows an error. `chain-red.log`: 0 of 2 with the fix reverted (that revert is the
planted defect); `chain-green.log`: 2 of 2.

### Slice 4 against Node: found, not equal, not fixed

I ran four scenes on both servers (two teammates in one call, two calls, B handing on to C, a chain of six bots past the
depth limit of 4). They are not equal, and there is no committed Node-versus-Rust test for them. What differed:
- `fanOut`: Node writes a fan-out id on the rows of a call that names several teammates; Rust writes none.
- A hand-off repeated after the first one finished: Node refuses it ("not sent again: it already finished and its result
  stands; send it with rework=true…", the call counts as failed); Rust's call counted as ok. This is the rework part of slice 6.
- The cloud task's `unread` is false on Node and true on Rust after the chain.
- The first turn of a work thread on a bot that can reach several teammates: Node's prompt is 12.7 KB, Rust's 4.3 KB
  (computer/browser paragraph worded differently); and later turns of the same session say "changed since this session
  started" on Node and "changes from turn to turn" on Rust.
- Teammates running at once settle in either order on Node; the comparison would need the inbox compared as a set.
- Depth, request and turn limits: not run against Node.

### Not done

Slice 3b (B paused, moved, busy; busy is still refused in words with nothing written), slice 5 (`assignment_status` wait that
settles) and slice 6 (rework, closed or archived work thread). Nothing was ported for them in this round.

### Final runs on this tree

- `final-affected.log`: the 17 hand-off files (coordinate-chain, -gone, -stop, -restart, -handoff, -route, -input,
  coordinator-restart, runtime-coordinator/-envelope/-record/-wake, handoff-run, -edges, -files, -stop, agents-tools): 198 of 198.
- `final-neighbours.log`: conversation-writes, task-writes and history, with `OMB_RUST_{ARCHIVE,BOT_API,BRANCH,DEFAULT,DISPATCH,
  EDIT,JOURNAL,LINK,MESSAGE_PIN,SSE,STARTUP_SSE,TASK_CREATE}_BIN` and `OMB_RUST_BIN` on the default release binary and
  `OMB_RUST_CONTRACT_BIN` on a contract-fixture build: 211 tests, 206 pass, 0 fail, 3 skipped, 2 todo.
- `final-cargo-test.log`: `cargo test --locked --all-features` through `verification/with-upstream.mjs`: every test
  binary `ok` (the largest: 310 passed, 4 ignored; and 398 passed, 2 ignored), none failed.
- fmt, clippy `-D warnings` (default, `--all-features`, `--no-default-features`) and oxlint `--deny-warnings` clean.
