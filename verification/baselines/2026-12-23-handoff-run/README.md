# Work another place hands to a bot here (`botLink` hand-off run)

Pinned Node server v0.1.213 (commit 7e949472). Rust runs the work only with `OMB_CLAUDE_DISPATCH=1`. Without it a
hand-off is refused with a kept row and the hello lists no bot, as before.

Run from the repository root:

```
node verification/with-upstream.mjs node --test backend/rust/tests/differential/handoff-run.test.mjs
node verification/with-upstream.mjs node --test backend/rust/tests/differential/handoff-run-stop.test.mjs
```

`OMB_RUST_BIN` names the binary under test. Paths in the logs here show the repository as `<repo>`, the account's home
as `~` and the host as `fixture-host.local`.

## Which Node limits Rust ports, and which it makes stricter

| Node limit | Rust |
| --- | --- |
| Bots told in the hello (`directory`): not hidden, not moved away, id `[\w-]{1,128}`, at most 500, fields and order as Node, `paused` for a bot that takes no turn now, a new hello when the list changes | Ported exactly, and only when dispatch is on. The Chief of Staff is left out (stricter). |
| Grants: a computer that is managed by the desktop confines work from a place unless that place is let run commands (`openmausbot:link-commands` on the parent port: Cloud `on` and `places.cloud !== false`, other places `places["s" + key] === true`) | Rust cannot confine a turn (no guest folder, no shell-off). Stricter: it runs work only from a place that is let run commands, by the same message with the same reading (only `true` counts, nothing is granted until the desktop speaks), and refuses any other in Node's own words for an engine that cannot be confined (`engineRefusal`). Node would run that work confined. |
| Lineage (`owner-lineage.ts`): what someone but the person started is kept from crossing | Handing work out is not ported, so nothing crosses on. The turn text does not borrow the person's authority: it names the sending bot and place, says the request is not the person's own words, and that a bot's message is never an approval. Node's header says the work runs "on their behalf at your level". Stricter. |
| `level`: the bot's own approval level, Custom read as Auto for work a peer started | Told in the hello as Node does. Rust's dispatch runs only Ask turns, so a bot at another level is refused in words (stricter). |
| Chief of Staff | Refused in words (stricter). |
| Rooms (`groupId`, a thread with `:room:`), `mode: notify`, stand-ins | Refused in words (stricter). |
| Files that come with the work | Taken only when the spooled file's size equals the frame's `bytes`, and only over a link that asks this place; over a link this place asked, refused in words (stricter). |
| A paused bot, a bot held by a move, a bot that lives elsewhere | Refused as Node does, with the words Rust already gives a person who sends that bot a message. |

## What runs

- A `handoff` frame over either kind of link: the seven records Node writes (root and child assignment, events,
  `bot-link.json` peer, thread, work), a thread `@<name> · work` opened by the sender, the quiet "<name> asked me"
  line in the bot's main thread, the turn through the existing dispatch path, and the `result` frame kept and
  resent until `done`. A repeated frame, and a frame for work already done, change nothing.
- The turn's answer is the result text; an engine failure ends the child failed and the result says so.

## Differences from Node that remain

- The work thread's request row: Node writes a bot-role `@walk <text>` row; Rust keeps the provenance-headed request
  as the turn's own user row.
- The turn text (see lineage above).
- Node folds hand-offs from one bot into one line with a count; Rust adds a line for each.
- Rust refuses, where Node runs, the work listed above, and the work from a place not let run commands.
- A turn cut by a restart is not resumed (registered deviation): the child row ends as Rust's other cut turns end
  and the far place gets a `result` for it. After a graceful stop that result is the one the turn's own end gave
  (`provider_error`); after a kill, the one the start-up settle gave.
- The failure text of an engine that cannot start is Rust's, not Node's.

## How work ends without an answer

The far place always gets a `result`, unless it is the one that left. No turn is left running for a place that is gone,
and no row stays running or waiting (`handoff-run-stop.test.mjs`, both formats).

| Way | Rows | Far place |
| --- | --- | --- |
| It cancels work that waits (the turn never started) | root and child cancelled, "Stopped by <name>", as Node (same rows) | `result` stopped, as Node |
| It cancels work that runs | the turn is stopped; rows as above | `result` stopped, as Node |
| It cancels work Rust does not know | recorded as stopped | `result` stopped, as Node |
| `bye`, or the person unlinks that place | turn stopped, rows cancelled with "The link to <place> was turned off, so this work was stopped." | none: the place is gone |
| A second admin signs in | the link ends with the sign-in's own refusal, then as `bye` | none |
| The bot is paused while work waits (a hold by a move takes the same path, `bot_turn_refusal`, and has no test of its own) | the work is not started; its child fails | `result` failed with the pause words |
| The bot is deleted while work runs | the turn is stopped by the delete; the child ends stopped | `result` failed |
| The server stops while work runs | the turn ends as the engine's stop ends it; the result is kept and sent when the place asks again | `result` failed |
| The server is killed while work runs | the start-up settle ends the child failed; Rust does not resume | `result` failed, the child's words |

Gaps: a bot held by a move *while its turn runs* is not stopped (Node does not stop it either); only work still waiting
is refused. Pausing a bot that runs work does not stop that turn.

## Files

- `red-handoff-run.log`, `red-handoff-run-stop.log`: the two test files against the binary built from the parent
  commit (the first: 18 of 20 fail, the two that pass are the default-build ones which must not change; the second: 0
  of 16 pass).
- `green-handoff-run.log` (22 pass), `green-handoff-run-stop.log` (16 pass): against this commit.
- `defect-a-file-size-unchecked.log`: the size check removed; the file test fails on both formats.
- `defect-b-unlink-does-not-stop.log`: a link that ends no longer stops its work; the `bye`, unlink and second-admin
  tests fail on both formats (6 of 6).
- `gate.txt`: the checks run before the commits.

## Known gaps

- A hand-off whose files are not all in the spool when its frame arrives is refused in words, where Node asks again
  later. A place that sends the files first, as the pinned Node dialer does, is not affected.
- Result files (a bot attaching a file to its answer) are not sent back.

## Integration review

Changed after review: only queued rows this process holds are started, so rows Node left queued stay queued (unit test); the "asked me" line is published and in the snapshot at once (the first comparison now checks it; both formats failed before, pass after); a stop is matched under the workspace lease, so it cannot miss a turn that starts meanwhile (no test of its own); an unreadable or over-long grant line takes all grants back (no test of its own). `handoff-run` and `handoff-run-stop`: 38 of 38. The whole check is in `../2026-12-23-wave-four-gate/`.
