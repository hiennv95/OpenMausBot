# `move`: the routes that write (B3)

Pinned Node v0.1.213 (7e949472). A desktop-managed server with one owner. Rust does not advertise `botLink`, `botMove` or `move`.

## Slice 1: `/api/move/freeze` (GET, POST, DELETE) and what a frozen server refuses

Tested by `backend/rust/tests/differential/move-freeze.test.mjs` (formats 2 and 3, each against pinned Node on a copy of one seeded folder) and
`backend/rust/tests/write_routes.rs` (the list the test walks).

* **Where it is kept.** `moved.json` in the data folder: `{ v: 1, at, cloud?, place? }`, mode 0600, written whole (a staging file, `fsync`, rename). The same file pinned Node
  writes and reads, so each opens the folder the other froze. Frozen means the file is there when the server starts; a file that does not parse still freezes
  and names nothing. The file is read without following a link; a link named `moved.json` freezes (as `existsSync` does) and names nothing.
* **POST** takes `{ cloud?, place? }` as Node's schema does: `cloud` is trimmed, tab and newline taken out, must parse as a URL and be at most 300 code points;
  `place` is trimmed by JavaScript's rule, 1 to 120 code points; other keys are dropped; an empty body is `{}`. 35 bodies are taken or refused as Node does. A server already frozen answers 200 and changes nothing. A server with a bot working answers 409 `A bot is still working.`
  with `busy` and `what`, and writes nothing.
* **DELETE** removes the file, then lifts. Not frozen: 200 and nothing changes. A body that is not `{}` or `{ automations: "off" }` is 400.
* **Refused while frozen**, before any route: every method but GET, HEAD and OPTIONS on a path that is not under `/api/move/`, `/api/cloud-send/`,
  `/api/auth/`, `/api/workspace-backup/`, `/api/cloud/`, `/api/sync/`, `/api/shared-computers/`, and not `POST /api/desktop/shared-computer-control` or
  `POST /api/pair` (pinned Node answers that one before its route table). 409 `{ error, code: "moved" }`, naming the server of the person's own when the freeze named one.
  The test walks `tests/fixtures/write-routes.txt` (every route this binary registers with a method that writes; `write_routes.rs` fails when a route is missing from it)
  with POST, PUT, PATCH and DELETE and compares with Node: more than 150 refusals agree. A caller Rust does not know gets the route's own refusal, as Node's.
* **A paired phone** (companion headers with the companion token) gets 410 `home_moved` on every route but `GET /api/health`.
* **A page** (a GET that is not under `/api/` or `/.well-known/`, is not `/home`, `/rail`, `/point`, and whose last part has no extension) is 302 to `/home`.
* **Restart, kill -9, crossing.** A restart while frozen is frozen, a lifted one is not; a stray staging file does not freeze; `kill -9` after the freeze keeps it; each of Node and
  Rust opens the folder the other froze and both answer the same.
* **Callers.** Every caller of `cloud-send-callers.mjs` (owner, owner without origin, admin phone, chat phone, revoked phone, companion, browser page with and
  without the owner token, bot-link sign-in, no sign-in) on one owner, two admins and a member: 13 asks each, compared whole when Node or Rust answers 409 or 410, and
  Rust never answers 409 or 410 before the freeze.

### Differences left

* **Busy.** Rust names the first bot whose snapshot says it is busy, then the first room with a bot working. Node also looks at routine runs, hand-offs under way and a model
  sign-in, waits up to 30 minutes for anything that is not a turn answering, and counts a turn "paused" or "queued" separately. Rust waits for as long as a bot is busy.
  The differential has no fixture that holds a bot busy in both servers, so the 409 `A bot is still working.` answer is covered by unit tests only.
* **Turns.** Added at the merge: every path that starts a turn (a person's message, the queue, a late answer, a hand-off from a link) checks `moved.json` under the workspace lease, and a freeze
  holds that lease from its busy check to the marker, so no turn starts in between or after. `no_turn_starts_in_a_folder_whose_bots_moved_away` fails without the check. The hand-off path has no test of its own while frozen.
* **Companion.** A request a paired phone could never make (`GET /api/move/freeze`, `POST /api/auth/logout`, `/api/cloud-send/*`, `GET /api/bots/x`, `OPTIONS`)
  is 410 here, 403 or 404 on Node, which checks the phone's allow-list first. Rust has no copy of that list. The test pins which asks differ.
* **`{ automations: "off" }`** answers 501 in words and writes nothing: Rust keeps no routines, calls, webhooks, app events or waits to switch off, and a lifted
  freeze would let pinned Node run them when it opens the folder.
* **Nothing is stopped.** Node stops its routines, calls, waits, Telegram and memory upkeep when it freezes. Rust has none of these. Rust's bot-link dial loops stay
  connected; a hand-off that arrives is refused.
* **Not an exported Cloud.** `OMB_CLOUD_EXPORT_ONLY` is not read.
* **A failed write** (a read-only data folder) answers 500 `Could not save this move.`; what Node answers was not measured.
* Not run on Linux.

### Evidence

* `red-freeze.log`: the new tests against the binary before this slice: 24 tests, 0 pass, 24 fail.
* `green-move.log`: `move-freeze`, `cloud-send-*`, `bot-move-rest`, `bot-move-size`, `bot-move-states` and `desktop-readiness`: 185 tests, 184 pass, 1 fail.
  The one failure, `desktop-readiness`'s walk of the write routes, was the probe sending `{}` to `POST /api/move/freeze`, which now freezes; the test sends a body the
  route refuses. `green-desktop-readiness.log`: 11 of 11 pass after that.
* `defect-freeze-forgets-restart.log`: `Freeze::open` never reading `moved.json`: 10 of 24 fail (restart, crash, crossing, unreadable marker, both formats).
* `defect-freeze-blocks-the-moves-own.log`: `/api/cloud-send/` dropped from the routes a frozen server still takes: 10 of 24 fail (the route walk and the callers sweeps, both formats).
* `green-conversation-writes.log`: 111 tests, 104 pass, 2 fail, 3 skipped, 2 todo. The two failures ("a phone follows send…", "the phone receives Node's Stop label…")
  were not rerun on the base by this branch; see "After the merge".
* `green-mobile-standalone.log`: 15 tests, 13 pass, 2 fail (`paired` and the typed-code standalone session; `paired`'s parent is expected).
* `green-cargo-*.log`: `cargo test --bin omb-backend` 296 pass, 1 ignored; `--lib` 264 pass, 4 ignored; `write_routes`, `outside_json`, `bot_move_files` pass; run under
  `verification/with-upstream.mjs`. Formatting and clippy `-D warnings` on the default, `--all-features` and `--no-default-features` targets: clean.

## Slice 2: `POST /api/cloud-send/files`

Tested by `move-files-write.test.mjs` (formats 2 and 3, against pinned Node, each caller of the matrix; Rust's unit tests in `src/cloud_send/file_writes.rs`).

* Parts by offset into `tmp/move-files/<sha256>-<size>.partial`, opened without following a link and without waiting on a pipe, every folder opened from the data folder one step at a time, none a link.
  Wrong offset: 409 `{ received }`; a part longer than the smaller of 8 MiB and what is missing: 413; whole but wrong hash: 422 and the partial removed; whole: placed.
  A file already there is 409 unless it has the same hash (201 `stored: false`) or the move names it with `mode=replace` and `expect=<its hash>`; a bot coming back has the old file set aside under
  `move-back-kept/<bot>-<at>/…`. A file lands whole or not at all (linked into place from the partial, never written in place); a hang-up part way keeps nothing of the part.
* Only the owner: a phone or a member gets Node's 403. A path that is not a bot's file, a bot not on this server, a secret-class name: Node's refusals.
* Restart between parts goes on from the bytes kept; each of Node and Rust finishes a file the other began.
* The query is parsed by `cloud_send::bodies::put` (JavaScript's number reading: `0x10`, blanks, empty is 0; at most 2^53-1), with a fuzz target.
* Harness: `cross()` and the Node boot now copy `workspaces`, `task-workspaces`, `tmp` and `move-back-kept`. `desktop-readiness` and `cloud-send-gate` list the route as served.

Evidence: `red-files-write.log` (22 tests, 0 pass on the earlier binary), `green-move-s2.log` (209 of 209: move-freeze, move-files-write, cloud-send-*, bot-move-*, desktop-readiness),
`defect-files-overwrite.log` (a file in the way unlinked: 10 fail, in the conflict, bad path, link and restart tests, both formats), `defect-files-follow-links.log` (folders opened following links: 6 fail, the link and restart tests).
`green-conversation-writes-s2.log` and `green-mobile-standalone-s2.log` are the same 104/2/3 and 13/2 as before this slice; `green-cargo-*-s2.log` the cargo tests.
Left over: no fixture fills the disk, so "disk full" is untested; a hang-up is tested, a `kill -9` between parts is the restart test's.

## Slice 4 (part): `GET` and `POST /api/cloud-send/copied`

Tested by `move-copied.test.mjs` (formats 2 and 3, against pinned Node; 18 tests) and unit tests in `src/cloud_send/copied.rs`; the body has a fuzz target.

* `cloud-copied.json` in the data folder, the file Node keeps: `{ v: 1, bots: { <id>: [{ environmentId, label, first, at }] } }`, two-space indent and a newline, keys that look like array indexes first as JavaScript lists them.
  Written whole (a staging file, `fsync`, rename), read without following a link; one that does not parse or has any entry out of shape reads as nothing copied.
* GET: any caller the route lets in. POST: only the owner (Node's 403 for anyone else); only bots this server has are recorded; a place already noted for a bot moves only its `at` and label;
  `seen` bots are noted only when that place is already theirs. 22 bodies the schema refuses and 5 raw ones (broken JSON, empty, a reserved key) are compared with Node (status and file); unknown keys are dropped; 512 KiB limit.
* Restart, `kill -9`, and each of Node and Rust recording on the file the other wrote: the same file after each step (times set to 0 for comparison, because each server stamps its own clock).

Evidence: `green-move-s4.log` (227 tests, 225 pass; the 2 failures are one flaky `EPIPE` in `move-files-write` format 3, a client still sending 8 MiB to a server that had already refused the part. The test now asks such a refusal once more, and `green-files-write-after-retry.log` is 24 of 24, three runs in a row. Covers: move-freeze, move-files-write, move-copied, cloud-send-*, bot-move-*, desktop-readiness), `green-conversation-writes-s4.log` and `green-mobile-standalone-s4.log` (the same 104 pass, 2 fail, 3 skipped and 13 pass, 2 fail as before), `green-cargo-*-s4.log`; `red-copied.log` (18 tests, 0 pass before), `defect-copied-records-strangers.log` (bots this server lacks are recorded: 6 fail, in the recording and refused-body tests, both formats).

## Left at 501 (slices 3 and 4)

Every one answers 501 in words (its refusals before that — 403 for a phone or a member, 404 where Node's is 404, 405 — are Node's and are tested by `cloud-send-gate`):

* `POST /api/cloud-send/chats`, `/chats/settings`, `/chats/owner`, `POST /chats/attachment/:name`: **not started.** They write message rows and the room's settings into `messages.db` and registry parts with parents, order,
  active leaf and the snapshot and live event stream behind it. Needs: a writer of conversation rows from outside (a copy of `cloud-send-chats.ts`' insert and its lineage rules), the thread-row store
  switch (`OMB_THREAD_ROWS`), and a test that Node reopens the result. Rust has the reader (`/chats/rows`) only.
* `POST /api/cloud-send/scope` and every `?scope=` read: a scope is only useful to the reads that filter by it (`/manifest`, `/files`, `/chats*`); `/files` GET and `/chats*` do not take it, and `/manifest` stays 501. Answers 409 for `?scope=` as before.
* `POST /api/cloud-send/home`, `/lease`, `/arrived`: need the arrival record (`bot-arrivals.json`) and a lease on a bot's folder that the rest of Rust respects; Rust has neither.
* `/kind` (GET, PUT, DELETE): needs the bot's kind store and the skills listing with their enabled state.
* `/memory`: needs the learned and forgotten memory, team memory and the journal.
* `/manifest` and the root comparison (`GET /api/cloud-send`): need `canonicalJson`/`partHash` over logins, the vault, secrets, 1Password, connections, calls, routines, webhooks, app events and waits.
* `/changes`: needs the same hashes and the sync cursor.
* `/verify-secrets`: needs the vault and `PERSONAL_SECRETS`.
* `DELETE /api/move/freeze` with `{ automations: "off" }`: needs the routines, calls, webhooks, app events and waits stores.

## After the merge

On the merged tree with Rust 1.100.1, macOS: Rust tests that need no Node, 681 pass, 0 fail; `move-*`, `cloud-send-*`, `bot-move-*`, `bot-link*`, `handoff-run*`, `desktop-readiness`,
`conversation-writes` and `mobile-standalone-baseline`: 633 tests, 626 pass, 2 fail (`paired` and its parent), 3 skipped, 2 todo. The two `conversation-writes` failures of the branch runs above did not appear; their cause was not found.
Not run: Linux, the fuzz targets, the Rust tests that need Node.
