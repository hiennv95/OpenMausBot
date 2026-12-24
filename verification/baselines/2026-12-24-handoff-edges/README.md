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
