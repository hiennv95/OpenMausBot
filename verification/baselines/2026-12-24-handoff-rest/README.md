# The rest of a bot-to-bot hand-off (`coordinate_bots`), pinned Node v0.1.213 against Rust

Each slice is a test that drives pinned Node and Rust the same way on data formats 2 and 3, with the fake engine, and compares the
coordinator's record (`assignments`, `assignment_events`, `inbox`), every conversation the hand-off touched, the bots' tasks and the
prompts the engines received. Waits are on observable conditions; there are no sleeps. Logs in this folder are scrubbed of home paths,
temp folders and host names.

## Slice 1: the parallel-thread limit

`backend/rust/tests/differential/coordinate-capacity.test.mjs`, both formats, `threads.maxConcurrentPerBot: 1` in `config.json` on both sides.

| scene | proves |
| --- | --- |
| the teammate's one slot is taken by a person's turn, then a hand-off arrives | the row waits `waiting for a free thread slot: cloud is already running 1 of 1 threads at once` (the `held` event, word for word), and runs once the slot is free |
| the teammate's standing work thread is busy and the teammate is full | the second hand-off goes to the standing thread and waits there (`waiting for an earlier turn in that thread to finish`) instead of opening another thread |

Node's rule (`botAtThreadCapacity(bot, undefined, true)` for work a bot starts, `maxConcurrentChildThreads`, words of `createQueuedReason`):
the teammate's threads that run a turn are counted against the limit `threads.maxConcurrentPerBot`, else the machine's default
(`default_thread_limit`, the one the settings status already reports), else 16 where Node's memory gate decides (Rust has no gate). Rust
before: a teammate with three busy threads was refused "not ported ... limit of parallel threads", and a teammate under that was started
whatever its limit. Now the runtime holds a row whose bot has no free slot (`Runtime::slotting`), `assignment_status` and the
outstanding-assignments words say the same, and a full teammate keeps the standing thread (`besideBusy`'s `full`).

Logs: `s1-red.log` (the tree before: 0 of 4; Node held the row and Rust ran it), `s1-defect.log` (one planted defect, `>=` made `>` in
the slot test: the two "waits for a free slot" scenes fail, 2 pass; reverted), `s1-green.log` (4 of 4).

Found by the second scene and fixed: Node leaves a closed standing work thread that is still unread (a person's turn ran there) marked
as due (`openedBy.closesAt`) instead of archiving it, and takes the mark off when new work or a message reopens it. Rust did neither.
Rust now writes and removes the mark; **it does not archive the thread when the person later reads it** (Node's `createHandedClose.look`).

### Masked or relaxed, and why

- `openedBy.closesAt` is compared as present or absent (its value is the clock): `coordinate-edge-rig.mjs` `look`.
- Everything else is compared whole; the masks of `coordinate-many-rig.mjs` apply as in the earlier folders (inbox as a set, the place of
  the result rows, the state words of the LIVE TEAMMATES block).

### Not done in this slice

- Node's note in the asker's chat once a hand-off has waited 30 seconds (`createQueuedNotes`): not written by Rust, not tested (it
  would need a 30 second wait).
- A bot's own `maxThreads` and Starter's one thread per bot: no bot of this backend carries the first, there is no plan for the second.
- A room's turn held against the teammate (`activeGroupTurnForBot`): Rust runs no room turns.
