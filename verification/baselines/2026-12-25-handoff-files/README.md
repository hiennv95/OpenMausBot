# Hand-off files and `attach_file` (plan task B3)

Pinned Node v0.1.213 (`7e949472`) against Rust, on data formats 2 and 3, isolated fixtures and the fake Claude CLI only.
Run through `verification/with-upstream.mjs`. The default release build is used for every `OMB_RUST_*_BIN`; the
`--features contract-fixture` build (`OMB_RUST_CONTRACT_BIN`) only for `conversation-writes`.

## What matches Node

| Step | Test | Compared |
| --- | --- | --- |
| `attach_file` in a person's turn | `attach-file.test.mjs` (formats 2, 3) | the conversation's rows and chips, the frames a phone hears, the store's file names, modes and bytes, and a follow-up turn in the same conversation |
| | `attach-file-words.test.mjs` | the tool answer of 44 cases word for word: success, rename, absolute and nested paths, `..`, links (file and folder), a link back inside, secret folder, directory, device, `/etc`, URL and `file://`, unsupported type, empty file, over 100 MB and over 10 MB (image), bad arguments, the 11th in a turn, a wrong token |
| `files` on `coordinate_bots` | `coordinate-files.test.mjs` | runtime rows, events, conversations, tasks, prompts (with the receiver's note), the ledger `handoff-files.json`, the inbox folders and the store, with names, bytes and modes |
| | `coordinate-files-words.test.mjs` | 13 cases in Node's words (6 files, missing, outside, link, directory, type, 101 MB, answers with files, bad arguments); store and ledger stay empty |
| Files returned with a result | `coordinate-files-returned.test.mjs` | the same as above for files a teammate attaches while it works (chips on the result line, copies in the asker's inbox, told once to the resumed turn); a result withheld because its asker was deleted places nothing |
| Clean-up | `coordinate-files-cleanup.test.mjs` | a deleted receiver, 30-day and 2000-batch retention on a seeded ledger, a teammate stopped while it holds files (record, conversations, disk), and a restart in the middle (Rust only: ledger, copies and store unchanged) |

Counts: 19 new tests (`repeat-new-tests.log`: five runs, 19 pass each, none fail). Existing suites
(`coordinat*`, `handoff-*`, `agents-tools`, `conversation-writes`): 286 tests, 276 pass, 3 skipped (todo), 5 not passing in
`existing-suites.log`: three of those are `coordinate-input`, which needs `examples/coordinate_input` built; after building it
the file passes 3 of 3; two phone tests of `conversation-writes` get 404 from `/api/companion/pairing` on this build and fail the
same on the unmodified baseline binary (they need a companion-direct build). `conversation-writes` "deleting a bot ... with
dispatch on" is a todo-marked test (Node recreates turn journals).

Red runs: `attach-red.log`, `attach-words-red.log`, `files-red.log` (baseline binary of `rust/b3-handoff-rest`). Green:
`attach-green.log`, `repeat-new-tests.log`. Planted defects, each reverted: `attach-defect.log` (11 files per turn instead of 10),
`files-defect.log` (inbox copies 0644), `returned-defect.log` (an attached file not recorded for return), `cleanup-defect.log`
(a deleted bot's files not forgotten).

## Where Rust is stricter or refuses

- Hard links inside an allowed folder are accepted, as in Node (refusing them would break package-manager trees); a file swapped
  while it is read is stricter than Node: the copy is made in one pass that hashes what it stores.
- Pictures with a hand-off are refused whole (`not ported to the Rust backend: coordinate_bots with pictures`): Rust turns have no
  native image input, where Node turns the tag into an image block.
- Not ported: bot-link `crossed`/`carried` files, the Local VM mirror, Full-access reach, media cards (`mediaCards.shows`).
- Paths kept in rows and in the ledger use the data folder as configured, as Node does; the test masks the macOS `/private` prefix.
- Rust does not delete `task-workspaces/<bot>` when a bot is deleted (pre-existing); the ledger and inbox copies of that bot go.

## Review

Found by reading, fixed after the runs above, 21 of 21 tests on the fixed build:

- A resumed asker that works in its own folder was given the whole path of each returned file; Node gives `inbox/...`. New scene
  in `coordinate-files-returned`, 2 of 2 red before the fix.
- A turn that could not start kept its returned files marked as told, so no later turn heard of them. Taking that back also
  used a position in the ledger that moves when old batches leave it (`ledger::tests`).
- A call whose caller hung up (a stopped turn) could stop half-way: a stored file nobody names, a day's allowance kept.
- The turn is checked again once the workspace lease is held, so a file is not posted after its turn ended.
- A link where a conversation's folder was is no longer followed when copies are placed or removed (`ledger::tests`).
- The key for stored names is written whole or not at all.
- A result withheld from a deleted asker now also compares the record, conversations and tasks. One count is masked: the
  request's `executions`, which Rust counts after the asker's turn renews the budget because it starts the teammate later.

The full check then found one fault outside this work: a connected event stream that fell 500 frames behind was closed, where
Node keeps it until 4 MiB wait for it. A long reply in small pieces reached that on a busy machine (1 failure in the run, 0 of 8
alone). A connected stream may now fall behind by size, not by count (`events::tests`, `workspace::tests`); a reconnect still
resumes within the last 500 frames. Two tests were corrected: one read only 50 of up to 60 journal entries, one did not wait
for a notice pinned Node sends by itself.
