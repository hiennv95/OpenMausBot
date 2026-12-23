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
* **Race.** Between the busy check and the freeze (one lock) a request already past the gate can still start a turn.
* **Companion.** A request a paired phone could never make (`GET /api/move/freeze`, `POST /api/auth/logout`, `/api/cloud-send/*`, `GET /api/bots/x`, `OPTIONS`)
  is 410 here, 403 or 404 on Node, which checks the phone's allow-list first. Rust has no copy of that list. The test pins which asks differ.
* **`{ automations: "off" }`** answers 501 in words and writes nothing: Rust keeps no routines, calls, webhooks, app events or waits to switch off, and a lifted
  freeze would let pinned Node run them when it opens the folder.
* **Nothing is stopped.** Node stops its routines, calls, waits, Telegram and memory upkeep when it freezes. Rust has none of these. Rust's bot-link dial loops and the
  hand-off runner (`OMB_CLAUDE_DISPATCH=1`) are not stopped by a freeze; the writes that start a turn are refused.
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
  fail the same way before this work.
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
