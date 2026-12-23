# `move`: chat writes of `/api/cloud-send` (B3, part 2)

Pinned Node v0.1.213 (7e949472). Base of this work: 86d071f4.

Base run of `conversation-writes` and `mobile-standalone-baseline` on 86d071f4 before any change (`base-*.log`): conversation-writes 111 tests, 104 pass, 2 fail, 3 skipped, 2 todo
(the two failures are "the phone receives Node's Stop label…" and "a phone follows send, first text, Stop…"); mobile-standalone 15 tests, 13 pass, 2 fail (`paired`, and the typed-code
standalone session). They fail the same way after each commit below, and nowhere else.

## Slice 1: `POST /api/cloud-send/chats`

Served only when the send adds nothing, which is the answer to a repeated send and to a send whose bot, room or thread is not here. Anything that would add a row,
a conversation or a room answers 501 in words, writes nothing, and says so. The decision is the one Node's `addSentChats` / `planChatMerge` makes with a live roster
(`src/cloud_send/sends.rs`): busy threads and rooms wait; a bot that is not here waits; a thread removed here (sent before, not listed, no rows) is removed; a direct room waits;
a room this server lacks waits unless it could be made (then 501); rows of a thread whose owner is that bot or room add only when one is not held; a thread nobody here owns adds only
with a task and no rows (a new conversation, then 501); everything else is taken without a change.

Tested by `backend/rust/tests/differential/move-chats-send.test.mjs` (18 tests, formats 2 and 3, against pinned Node): every conversation of the fixture sent again, one at a time, with
fewer rows, with no rows, under another owner; bot and room not here, removed and waiting; 40 bodies the schema refuses and 4 that do not parse, compared whole; the three kinds of
send that add (a row to a conversation both have, a new conversation, a new room): Node takes them, Rust answers 501 and its messages.db rows, active leaves and bots stay what they were; every caller
of the matrix on one owner, two admins and a member; a repeat after a restart, after `kill -9`, and with each server on the other's folder.

* `red-chats-send.log`: the tests against the base binary: 18 tests, 0 pass.
* `green-differential-s1.log`: move-freeze, move-files-write, move-copied, move-chats-send, cloud-send-*, bot-move-rest/size/states and desktop-readiness: 245 tests, 245 pass, 0 skipped.
* `defect-chats-send-partial-rows.log`: a send of rows that are all new is taken as adding but one with some held is not (the "any" turned into "all"): 4 of 18 fail (the refused-whole test, both formats, and the
  matching tests that sent it again).

Cargo (under `with-upstream`): `--bin omb-backend` 297 pass, 1 ignored; `--lib` 279 pass, 4 ignored; fmt and clippy `-D warnings` clean for default, `--no-default-features` and `--all-features`.

### What a send that adds needs and Rust lacks

* Merging sent rows into a conversation both sides have: Node's `mergeThread` places the rows on the visible path among the ones here by time, turn by turn (`interleave`), relinks the rows
  after them and moves the active leaf; Rust has none of it, and its only importer (`import_fork`) refuses a conversation that exists.
* Rebasing the paths the sender's folder gave rows (`restorePaths`: field names, mentions in text, Windows and POSIX forms).
* The conversation's entry in a bot's or room's list (`carriedTask`) and a room made from a sent one (`createGroup`, `patchGroup`): Rust has no room writer.
* The in-memory note of a thread's newest activity that Node keeps (`noteThreadActivity`), the writing of it into the registry on the next flush, and the events that tell open apps.
* The owner's stamp on a sender's own lines (`stampOwner`) for a phone session that owns the server.

## Slice 2: `POST /api/cloud-send/chats/attachment/:name`

Kept as Node keeps it (`saveNamedAttachment`): the name must match an attachment's (else 404 "no such attachment", whatever the method); a length past 100 MiB is 413 before the body is read;
a regular file already there is the same upload (200 `stored: false`, the body drained, 413 past the limit); a folder or a link there is 409 "attachment target exists and is not a regular file"
and nothing is written through it; otherwise the body goes to `.openmaus-upload-<uuid>-<uuid>.partial` (mode 0600, opened O_EXCL|O_NOFOLLOW inside the attachments folder, which is opened without following a link),
and is linked to its name whole (201 `stored: true`), the partial removed on every way out including a hang-up. A store with no room is 507 `{ error, full: true }`, counted against `OMB_ATTACHMENTS_MAX_BYTES`
(512 MiB) by the same measure the app's own uploads use. No owner check: Node has none.

Tested by `move-chats-attachment.test.mjs` (22 tests, formats 2 and 3, against pinned Node): whole file of 5 MiB and the same name again, different bytes under a taken name, empty body, chunked body, 44 names and methods that
are not attachments, a folder and two links in the way (nothing outside written), a length past the limit, a hang-up part way (no partial or file left), restart, `kill -9` and each server on the folder the other kept,
and every caller of the matrix on one owner, two admins and a member. Two unit tests in `attachments.rs` cover the full store (507) and the partial left by a broken body.

* `red-chats-attachment.log`: against the base binary: 22 tests, 0 pass.
* `green-differential-s2.log`: the whole differential run of this slice: 267 tests, 265 pass, 2 fail, 0 skipped. Both failures are one race in the file-tree walk of `move-files-write.test.mjs` (a transient `tmp/omb-claude-read-*` entry of Node's vanished between listing and `lstat`); the walk now skips an entry that vanished, and the file ran 24 of 24 three times in a row afterwards.
* `defect-chats-attachment-follows-a-link.log`: the existing file looked at through a link: 4 of 22 fail (the link test, both formats, and the main test that holds it).
  A first defect (no check that what is there is a regular file) was not caught: the check after the body is drained makes it harmless, so it is not a defect of behaviour.

Differences: Node counts the bytes other uploads still receiving have reserved; Rust counts what is in the folder and the chunk in hand, so two uploads that together would not fit can both be taken.
Node follows a link at `attachments` itself; Rust opens it without following and answers 503. Not tested differentially: 507 (no fixture sets the limit in both servers), a 100 MiB body.

Cargo for slice 2 (under `with-upstream`): `--bin omb-backend` 299 pass, 1 ignored; `--lib` 279 pass, 4 ignored; fmt and clippy `-D warnings` clean on the default, `--no-default-features` and `--all-features` sets. `conversation-writes` 111 tests, 104 pass, 2 fail, 3 skipped, 2 todo and `mobile-standalone` 15 tests, 13 pass, 2 fail: the same ones as the base run.

## Slice 3: `POST /api/cloud-send/chats/settings` and `/chats/owner`

Both keep Node's order: 403 for a caller that is not the owner, then Node's body checks (413, "invalid JSON body", the schema's 400), then the work.

* `/chats/settings` answers `{ v: 1, changed: 0 }` and writes nothing when no conversation named could take a setting: a bot conversation whose task already has what is sent (model, approval,
  snooze, a project this bot has), a room thread that has its time limit, a thread nobody here has, a task that does not exist. When any could (a setting its task lacks, taking every model and approval level this
  server could run, or any audience floor on a room), it answers 501 in words, changes nothing, and does not look at the rest. Node would then answer with a count of what changed, which Rust cannot write.
* `/chats/owner` answers `{ v: 1, stamped: 0 }` for this computer's own session (Node marks nothing there) and for any session when none of the ids named is a line of the owner's (a person's line or an answered card
  with no owner yet, by the same test as `/chats/verify`'s `unstamped`); otherwise it answers 501 in words and changes nothing.

Tested by `move-chats-settings.test.mjs` (18 tests, formats 2 and 3, against pinned Node): 8 sends that change nothing and 29 bodies the schema refuses, compared whole; 5 sends that would set something (Node takes them, Rust answers 501 and its rows and bots stay);
every caller on one owner, two admins and a member; and the owner route on this computer's own session (0 marked, both) and a paired phone's (Node marks 2 lines, Rust 501, rows unchanged).

* `red-chats-settings.log`: against the base binary: 18 tests, 0 pass.
* `green-differential-s3.log`: 285 tests, 284 pass, 1 fail, 0 skipped. The failure is a boot of pinned Node's verification fixture in `cloud-send-files.test.mjs` ("verification fixture roster differs from its seed"), a test and code this slice does not touch;
  `green-rerun-cloud-send-files.log` is that file run again: all pass.
* `defect-chats-settings-audience-floor.log`: an audience floor on a room no longer counted as something that could change: 4 of 18 fail.

Cargo for slice 3 (under `with-upstream`): `--bin omb-backend` 299 pass, 1 ignored; `--lib` 281 pass, 4 ignored (the new `settings` unit tests included); fmt and clippy `-D warnings` clean on the three feature sets. `conversation-writes`
111 tests, 104 pass, 2 fail, 3 skipped, 2 todo; `mobile-standalone` 15 tests, 13 pass, 2 fail: as on the base.

### What these two need and Rust lacks

* `/chats/settings`: a writer of a task's own settings (`patchTask`, `patchGroupTask`, `patchGroup`) that saves the registry and tells open apps, the list of model instances this server runs (`instanceExists`) and
  which approval levels a model supports (`approvalSupported`), and `narrowestAudience` / `audienceEquals` for the floor.
* `/chats/owner` on a phone session: a writer that changes one stored message (`patchMessage`) with the owner's `sender` or answered card, in a thread's rows and in the owner-only line cache, and the event to open apps.
