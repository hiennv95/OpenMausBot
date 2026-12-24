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
