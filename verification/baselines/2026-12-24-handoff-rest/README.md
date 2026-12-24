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

## Slices 3 to 5 and 7: consultations, a project folder, a Chief of Staff

Each is compared like slice 1 (`coordinate-consult`, `coordinate-folder`, `coordinate-chief`: 4 scenes each on formats 2 and 3). Red logs
(`s3-red.log`, `s4-red.log`, `s5-red.log`) are the tree before; green logs `consult-green.log`, `folder-green.log`, `chief-green.log` (4 of 4
each); planted defects `consult-defect.log` (consult recorded as work: 0 of 4), `folder-defect.log` (the folder dropped: 2 of 4 fail),
`chief-defect.log` (a Chief never marked: 2 of 4 fail). All reverted.

- **Consultation** (`mode: "consult"`): recorded as Node does, worded as a question, and the teammate's work thread does not carry
  `forOwner`. The consulted bot has no other limits in Node (same tools, same level); neither has it here. A consult with `reply: none`
  was already refused at the route as Node does. A notice (`resume` false) is still refused in words.
- **Project folder**: an asker whose conversation works in a folder outside the data directory hands the teammate's new work thread that
  same folder (Node's `sharedProjectFolder`: the folder must exist, a link is followed, a folder inside the data directory is not
  shared); `in_my_folder: false` keeps the teammate's own folder. A side fix the comparison needed: the folder a turn pins is now
  also written into the live conversation list, as Node shows it (`cwd` was missing from every task after its first turn, and every
  earlier comparison dropped that field).
- **Chief of Staff**, asker and teammate, at the Ask level: the request's `requester.chief` flag is set as Node sets it (a Chief of Staff, or
  a person's MausBot, which has the Chief's powers when it has no named person), and the teammate is handed work without the old refusal.
  The Chief's level passing down (`delegatedLevel`) is a no-op at Ask, which is the only level this backend runs.
- **Rooms** (slice 7): still refused in words, now naming what is missing: this backend runs no bot turns in rooms, and its work record
  has no room destination (`Runtime` refuses a group destination). Not tested beyond the unchanged refusal.

## Slice 6: other approval levels. What was kept (issue 9726)

While milind-soni/OpenMausBot#9726 is open this backend runs nothing without asking. Kept as it was, and tested in Rust only
(`coordinate-levels`, edits, auto and full, both formats, 6 of 6; `levels-defect.log`: with the check removed 4 of 6 fail):

- a hand-off **to** or **from** a bot stored above Ask is refused in words, naming the issue, and nothing is written: no row, no work thread,
  no request line for the teammate;
- no engine process of the place runs with a permission mode other than the default (`--permission-mode default`);
- a place with a bot stored at Full does not start any turn at all ("Could not start Claude."): Rust's dispatch refuses to prepare it
  (`claude_dispatch/prepare.rs`, "Claude dispatch requires Ask approval"), so nothing runs either.

Not done: recording, comparing or wording any level above Ask as Node does, and passing a Chief's level down: both would be a way to run
something without asking, so they stay refused.

## Slice 2: files with a hand-off, and files a teammate gives back — NOT DONE

Still refused ("with answers or files"). What is missing, and not just a wording: Rust has no `attach_file` tool at all (the catalog lists
it, nothing serves it), so a teammate cannot give a file back; and Node's hand-off files (`host/handoff-files.ts`: the ledger
`handoff-files.json`, the attachment store written through `saveBotAttachment`, inbox copies, the 5 files per message, 20 per assignment,
1000 files and 5 times the file limit per day, the note `forTurn`, the chips on the rows) have no counterpart here except
`bot_link_file.rs`, which moves bytes between places. It needs an attachment store and the tool before any of it can be compared.

## Not done, not run, differences

- Slice 2 (above); "Claude turn failed." against the engine's words; the bytes of the first prompt before `<clock>` for a handed-off turn.
- Node's note in the asker's chat after 30 seconds of waiting; a due thread (`closesAt`) is never archived once read; a bot's own
  `maxThreads`, Starter's one thread and the memory gate (Rust: 16 at most) are not modelled.
- The slices 3, 4 and 5 are one commit, since they share hunks of `handoff.rs`.
- `OMB_RUST_CONTRACT_BIN` for the final runs is a `--features contract-fixture` build of the same tree.

## Final runs on the tree of the last commit

- Differential set (`final-differential.log`: coordinat*, handoff-*, runtime-*, agents-tools, conversation-writes, task-writes, history,
  desktop-readiness; default release build as `OMB_RUST_BIN`, a `--features contract-fixture` build as `OMB_RUST_CONTRACT_BIN`):
  483 tests, 456 pass, 5 fail, 20 skipped. The 5:
  - three tests on data format 2 in `task-writes` / `conversation-writes` (`choosing a conversation version`, `editing a request`,
    `retry ... keeps an automation line`) fail with "task writes require workspace format 3" from the contract-fixture build; they fail the
    same way on the tree before any change (`recheck-format2-baseline.log`, the baseline binary);
  - two phone tests (`a phone follows send ...`, `the phone receives Node's Stop label ...`) fail with 404 when the contract-fixture build
    is the contract binary; they pass (2 of 2, `recheck-phone.log`) when the default build serves as both.
  None of the five touches a hand-off. I did not rebuild the tree before my changes with `contract-fixture` to prove the three format 2
  failures there; the baseline binary was a default build.
- `cargo test --locked --all-features` through `with-upstream`: 62 suites, 932 passed, 0 failed, 16 ignored (`cargo-test-summary.log`).
- `cargo fmt --check`, `cargo clippy --locked --all-targets -D warnings` with default, `--all-features` and `--no-default-features`, and
  `oxlint --deny-warnings backend/rust/tests/differential`: no findings.

## Review

Review added a bot's own `maxThreads`, which outranks the saved number (`coordinate-capacity`, "its own limit of threads, over a higher saved one"): 2 of 2 red on the build before the change, green after it. Where the text above says that number is not modelled, this replaces it.
