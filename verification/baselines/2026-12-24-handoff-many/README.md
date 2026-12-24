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
