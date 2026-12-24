# Move memory: reads and merge (2026-12-24)

Pinned Node v0.1.213 (commit 7e949472) against the Rust backend, formats 2 and 3, every kind of caller
(`callers` in `cloud-send-callers.mjs`), full equality of status, headers, body and the memory files after the
request. Isolated fixtures and the fake engine only.

## What is served now

- `GET /api/cloud-send/memory` (both modes) and the manifest's `memory`, `journal`, `learned`, `forgotten` lists.
- `POST /api/cloud-send/memory`: files, journal rows and learned facts (`src/memory/adopt.rs`,
  `src/cloud_send/memory.rs`), About me saved to `config.json` as Node's `saveConfig` saves it
  (`workspace/history/cloud_send/config_save.rs`), a dated copy first, the file replaced atomically, the
  config frame sent to open apps.
- Still refused with 501: team context and team memory (Team Cloud), a `config.json` with `browserProfiles`
  or a shape Node would read differently, a memory file that is not UTF-8.
- Not done: `PUT /api/cloud-send/kind` for `bot:` keys (slice 3). It answers 501 after validating the envelope, as before.

## Tests

| File | Proves |
| --- | --- |
| `move-memory-read.test.mjs` | reads equal to Node: notes, topics, logs (mtime ties set alike on both sides), seed/blank bots, learned facts, forgotten, every caller, scoped manifests, symlinked note, unreadable journal and learned, a 620-row journal |
| `move-memory-merge.test.mjs` | merge equal to Node, with the memory files compared after each request: pieces, front matter, bad paths in `failed`, journal rows once and in time order, About me once, never after a removal, no room, the config frame, every caller, a config that is not JSON, an array, a string or unreadable is left as it is (503), a repeat adds nothing, restart, kill -9 mid-write (each file whole, sending again finishes it), each server opening the other's folder |
| `move-memory.test.mjs`, `move-manifest.test.mjs` | the earlier refusals, with the two cases that are now served removed |
| unit tests in `adopt.rs`, `cloud_send/memory.rs` | adopt and merge rules; `cargo test --lib memory`: 22 passed |

Red before the change (read test, Rust of the previous commit): every subtest failed in both formats except the
team-memory refusal one (Rust answered 501 where Node answered 200 with files and journal); the log was not kept.
Green after: 22 of 22 (`read-green.txt`). The merge test was written after the code and was red only on the way
(its first runs failed on masks, on a wrong count of mine, and on Node's restarted copy not carrying the journal).
Planted defects, both caught and reverted (`planted-defects.txt`): a manifest line hash of 11 characters instead of 12
(read and merge tests fail), and an adopted journal row marked revertable (merge test fails).

## Masked fields, and why

- `space` of the manifest: the free bytes of the disk, the same disk for both but read at different moments.
- Journal rows a merge writes itself (`actor: import`, `via: move`): random `id` and `at` = the moment; in the
  manifest's journal ids, every id that is not one of the test's own (`r1`, `j2`, ...).
- `config.json`: each fixture writes its own file, so only `profile` is compared. Dated copies are counted, not read
  (the time is in the name). The `team:` key of `section-contexts.json` is random and left out.
- The config frame: kind and `profile` only. The rest of that frame differs between the servers for reasons that
  have nothing to do with this route (Rust has no browser tools yet, `roomFeed`, `savedStepsHere`, ...).
- The manifest's About me hash after a restart or opening the other's folder: the harness boots a Node
  copy that is written from the fixture and does not carry the person's settings file.
- The harness's restarted Node copy does not carry `memory-journal/` and `profile-learned.json`; the test copies
  them from the Rust folder (and the other way), which is the "opens the folder the other wrote" step.

## Differences from Node

- A memory file that is not valid UTF-8: Node reads it with replacement characters; Rust refuses the request (501).
- A file name the ICU collation of Node sorts differently from the one implemented here (accents, capitals, a
  few scripts) could order equal-mtime files differently; accents and capitals are tested.
- A `config.json` that cannot be read (mode 000): Node answers 503 with its message; Rust answers 403 or 503,
  because it cannot tell the owner without the file. It refuses, and nothing is written.
- Node's `saveConfig` re-reads the file; Rust's backup name uses UTC, Node's local time.
- `config.json` with `browserProfiles` is refused (501): Node rewrites those on save.

- An index, a journal or a `profile-learned.json` that is there but cannot be read: Node takes it for an empty one and writes over it, so
  what it held is lost. Rust answers 500 before it writes anything and leaves every file as it was (`a memory file that is there but
  cannot be read is not written over`: red before the check with 200, green after).

## Final runs (tree of the last commit)

`final-run.txt`: one line per file of `cloud-send-*`, `move-*`, `desktop-readiness`. In that run
`move-arrived` failed twice by 1 ms in "Node kept the time Rust's file named" and `move-manifest` failed the two
cases that asserted the old 501 for memory and learned facts. The test was corrected, and both files were run
again: 32 of 32 and 38 of 38.
