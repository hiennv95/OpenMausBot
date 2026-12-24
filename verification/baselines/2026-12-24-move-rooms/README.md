# Move: rooms a send makes, adds to, narrows (evidence)

Pinned Node v0.1.213 (7e949472) against the Rust backend, on data formats 2 and 3, `OMB_TEST_WORKER_BASE=60`.
Logs here are the output of `node verification/with-upstream.mjs node --test <file>`; home paths and host names are not in them
(the fixtures live under the system temporary folder and the tests print none).

## Slice 1: a send makes a room this server lacks

- `cloud_send/made.rs` is Node's `openRoom` and `Store.createGroup`: the members this server has (order and repeats kept), the default
  responder normalised as `normalizeGroupDefaultResponder` does, the department name cut by UTF-16 units (`slice(0, 60)`), `setupCompletedAt`
  taken as "set up" for any value but null, the sent task's keys put over the room's first task one by one. `registry::create_room` writes
  the room at the front of the list with its first task (format 2: `groups.json` whole; format 3: the task's `threads` row and the roster
  in one journalled step, as the other roster writes); `register_department` adds a department as `ensureSections` does.
  `cloud_merge::make_room` tells open apps in Node's order: `sections` (when new), `group` as `createGroup` leaves the room, `group` with the
  sent task's keys on it; rows then go as rows into a room both sides have (one more `group` frame).
- `move-rooms-made.test.mjs` (28 tests): the answer, `messages.db` row for row, `groups.json`/`threads` rows, `GET /api/bots`, `GET /chats` and the
  frames, equal to Node's on formats 2 and 3: a room with a new department, a task and a member this server lacks; the same send again; 18 ways
  to say the default responder, the department and the set-up mark; a room with no task sent; a room with no rows (and rows for it afterwards,
  which is the state a kill leaves); order-moving rows; rows before the present; rows whose first line has a parent nobody holds; rooms that
  wait (no member here, thread live, none given) or are removed; every caller of the three server shapes; restart, `kill -9` and each server
  opening the other's folder (`section-contexts.json` is now among the files the harness copies); `kill -9` while 1200 rows of 3 KB go in
  (polled on `groups.json`, no sleep), then the send again.
- Masked, and nothing else: the room's `createdAt` and its `setupCompletedAt` (the same reading), and `createdAt`/`updatedAt` of the room's first
  task while they equal that reading. Node takes them with `Date.now()` in `createGroup`. Each is first asserted to be a time since the test began
  and, for `setupCompletedAt`, to equal `createdAt`. Rows are sent after the present so `updatedAt` is Node's `max(now, newest)` = the newest row,
  unmasked; two tests send rows from the past, where it is `now`, masked as above. The owner's person key in a row's `sender` is read as `<owner>`
  on both sides, as in the earlier steps.
- Refused whole with 501, nothing written (each asserted against Node making it): a room whose `roomInfo` carries an audience floor (slice 3), a
  sent task that names another thread than the conversation, a conversation ID of fewer than 8 or more than 128 characters (the registry's
  recovery journal takes none other), a new department while a bot is Chief of
  Staff (Node may put the Chief in charge of it; unit-tested, not in the differential test), and a department name Node would cut inside a
  character.
- Red: `red-rooms-made.log`, 12 of 12 top-level tests fail (the build before answered 501). Green: `green-rooms-made.log`, 28 of 28.
  Planted defects (`defects-rooms-made.log`, both at once): the made room put at the end of the open apps' list, and the responder fallback
  "first member" turned into "mentions": 18 of 28 fail.

## Slice 2: a send adds a conversation to a room both sides have

- `registry::append_carried_room_task` puts the conversation's entry at the end of the room's list (format 2: `groups.json` rewritten whole;
  format 3: a `threads` row under the room, one journalled generation step) before its rows, so rows never exist without an entry.
  `sends::carried_room_task` is Node's `carriedTask` for a room (the sender's task keys only; `updatedAt` = newer of its creation and its newest
  row; `lastThreadOrderAt` from moves-to-top rows). `pinned: false` is not stored, as in Node. One `group` frame follows, before the rows.
  A second conversation of a room the same send makes now works as well, so the slice-1 refusal for it is gone.
- `move-rooms-added.test.mjs` (26 tests): answer, rows, records, bots, listing and frames equal to Node on formats 2 and 3 for: every task key
  and the keys a room's task must drop; the same send again (nothing added); null/false keys; two conversations in one send; ordered and
  unordered rows; row key order and routine owner tag; removed / row-less / other-thread-task conversations; refusal of non-whole times with nothing
  written; every caller of three server shapes; restart, `kill -9`, each server opening the other's folder, repeated send adds nothing; `kill -9` while
  1200 rows of 3 KB go in (polled on the entry showing, no sleep), then the send again finishes it.
- No field is masked in this slice (all times come from the send).
- Red: not recorded as a separate run (implementation was written before the test run); `first-run-rooms-added.log` is the first run, 10 fail, which
  found `pinned: false` being stored. Green: `green-rooms-added.log`, 26 of 26. Planted defects (`defects-rooms-added.log`): entry put at the front
  and the announced list reversed: 23 of 26 fail.

After slice 2 `move-rooms-made.test.mjs` has 30 tests (the "second conversation of the room the same send makes" refusal became an equality
test, `green-rooms-made-after-slice-2.log`, 30 of 30). `move-chats-send.test.mjs` "what would add a room is refused" now sends a room with an
audience floor, which stays refused until slice 3.

## Slice 3: an audience floor that narrows a room

- `cloud_send/audience.rs` is `storedVisibility`/`parseVisibility`, `audienceWithin`, `intersectAudience`, `narrowestAudience`, `sameAudience` and
  `entryMatches` as pinned Node has them, applied the way Node applies them: every operation reads its inputs through `storedVisibility`
  again, so an intersection of more than 500 entries is `admins` the next time it is read. An entry is cut by JavaScript's `trim()` and tested
  with JavaScript's `\s` (U+FEFF is a space, U+0085 is not), not Rust's whitespace. The address rule is the two alternatives of Node's pattern, written without a regular-expression crate.
- A room a send makes keeps `audienceFloor` as sent, whatever truthy value it is (Node's `patchGroup` takes it unchecked), after `setupSkippedAt`;
  the first `group` frame leaves it out, the second carries it, as in Node. `POST /chats/settings` computes
  `narrowestAudience([room.audienceFloor, sent])`, writes it when it differs by `audienceEquals` (`registry::adopt_room_audience_floor`, a
  roster-only change, journalled in format 3), and tells open apps with one `group` frame after any time-limit frame. A floor equal to what the
  room holds, `null`, or `"everyone"` changes nothing and counts for nothing.
- `move-rooms-floor.test.mjs` (20 tests): 7 held floors (none, admins, two-address list, a domain, one address, a damaged string, three addresses) times
  33 sent ones (null, "everyone", "admins", empty and normalised and duplicated lists, domains, upper case, non-addresses, an extra key, non-objects,
  320- and 321-unit entries, 500 and 501 entries, no-break space, U+0085, `a@@x`, `@.test`, `a@b.c`, `a@b.`) on 231 rooms: answer, rows, records, bots, listing and
  frames equal to Node's on formats 2 and 3; a floor beside a time limit; the same floor again; a thread nobody has; 15 raw floors on made rooms
  (including `true`, `5`, `[1]`, `{x:1}`, which Node stores as sent); every caller of three server shapes narrowing, sending a room with a floor, and then
  reading `/api/bots` and `/chats`; restart, `kill -9`, each server opening the other's folder, the same send again changing nothing; `kill -9` while 231
  rooms are narrowed (polled on `groups.json`, no sleep): each room old or new, the send again finishes as Node's does.
- Masked: as in slice 1 for made rooms; `cursor` of `GET /api/bots` (per-server event cursor) is replaced on both sides. Nothing else.
- One difference found and **not** fixed (not a room's floor, outside this task): a caller with `x-openmausbot-companion` gets 403 from Rust and 200
  from Node on `GET /api/bots?messages=0`. The test asserts exactly this and nothing more, so a change either way is noticed.
- Red: `red-rooms-floor.log` (16 of 16 fail: 501, frames never come). Green: `green-rooms-floor.log`, 20 of 20. Planted defects:
  `defect-std-trim-rooms-floor.log` (Rust's `trim()` for JavaScript's: 8 fail), `defect-floor-in-first-frame-rooms-floor.log` (floor in the
  `createGroup` frame: 2 fail). A third, dropping `address.len() > entry.len()` from `entryMatches`, was not caught: the check is
  unreachable there (`audienceWithin` only asks it about entries that do not start with `@`), so it is an equivalent change.
- `move-chats-rooms`, `move-chats-settings` and `move-chats-send` each had a case that expected the refusal of a floor; they now expect Node's answer
  (settings) or use a still-refused room (a short conversation ID).

## Slice 4: a room that lists no conversations

Not ported; what was found, and what stays refused.

- Pinned Node never serves such a room. On format 2 it gives the room a first conversation while it opens the folder (`Store` constructor): the room's
  thread, titled from the first user line the thread holds (`titleFromMessage`) or `New task`, `createdAt` the room's own, `updatedAt` and
  `lastThreadOrderAt` the newest line's time, and writes `groups.json`. On format 3 Node refuses to open the folder at all
  (`RegistryLoadError missing_active_thread`: a room with no thread row means the conversation database "is an older copy").
- Rust does not start on such a folder (`unsupported workspace state: a room whose first thread Node titles from its transcript` on format 2; its
  layout check on format 3), and writes nothing. So the send-time refusal for a room that lists none (`sends::ROOMS`) can only be met by a folder edited
  while the server runs, never by a folder that was opened. Porting the open-time migration means Rust writing the folder when it starts, which no
  other part of its start does; it was not done.
- `move-rooms-empty.test.mjs` (2 tests): both formats; seeds a folder whose rooms list no conversation (format 3: the room's thread rows are deleted), lets
  Node open a copy (format 2: the first conversation, its keys and times asserted; format 3: the refusal asserted), starts Rust on the other copy and
  asserts it exits non-zero with the reason and that every file of the folder is byte-for-byte as it was. `green-rooms-empty.log`: 2 of 2.
  Planted defect (the empty-tasks refusal removed, `defect-starts-rooms-empty.log`): the format 2 test fails (1 of 2; on format 3 Rust still refuses for
  its own reason, so that test does not notice this particular defect).
- No red log: the behaviour tested exists before this slice.

## Slice 5: `<attached-…>` tags in a sent row's text

- Node moves the paths in a row's text with `restorePaths(...).message(row)`: `fromMarkdown` finds HTML nodes (a top-level HTML block, or HTML inside a
  top-level paragraph) that begin in column 1 and end their line, and only when `splitTranscriptAttachments` finds nothing in them but attachment tags
  does it rewrite each tag's `path` attribute (`escapeAttribute(rebase(path))`, and only a path that round-trips through that escape).
- `cloud_send/restore.rs` (`Paths::tags`) does not read Markdown. It does two things that are exact:
  1. A text with no tag whose path would change (found with the same pattern Node replaces with, the same entity decoding and round-trip rule, and
     `rebase`) is returned as it is: Node's edits are a subset of those tags, so it cannot change it either.
  2. A text that has a tag to change is read by a small line machine over only the lines whose Markdown meaning is certain (`classify`): blank,
     the tag alone in column 1, a line of letters, digits and `" .,;:!?'-"` that starts with a letter or digit and is no list marker, and a
     back-tick or tilde fence with an alphanumeric info string. A tag after a text line is a paragraph's inline HTML and is moved on its own; a tag
     after a blank line, a fence or the start begins an HTML block (type 7) that runs to the next blank line and is moved only if every line in it is a tag
     with a path; a fence inside such a block, a block quote, list, heading, indented or HTML line, a link definition, a `\r` or a NUL anywhere is **refused
     whole with 501**, nothing written.
- Proof is a generated corpus against pinned Node over the real route, not a hand-picked list: `move-rooms-paths.test.mjs` sends, one row per send,
  1500 messages made from 140 kinds of lines (tags of 30 shapes — inside the folder, outside, entity-encoded, raw `&` `<` `'`, empty, indented, wrong case,
  unclosed — and block quotes, lists, fences, HTML blocks of every CommonMark type, comments, `<pasted-text>`, link definitions, emphasis, back-ticks, blank
  lines) and 2500 longer messages made only of lines the machine reads, on formats 2 and 3 (seeded, the same on every run). Each is answered 200 by Node; Rust
  answers 200 with the row as Node stores it (compared column for column and as parsed JSON, `parentId` aside because it names the newest row before it, which
  differs where the other side refused one), or 501 with nothing written. Result: all four runs pass; 605 of 1500 and 1680 of 2500 served, Node changed
  the text of 471 and 1445 of them and Rust served and matched 259 and 1221; every refused text names a tag with the sender's folder in it. The 501s are the cost
  of not shipping a Markdown parser.
- Also tested in the file: the rows of a send whose text holds tags stay whole after a restart, `kill -9` while 1000 rows (2 KB each) go in (polled on
  `messages.db`, no sleep) and each server opening the other's folder, with the send again adding nothing. **That test found a defect in the earlier
  step, now fixed:** for a bot's conversation Rust wrote the rows and then the conversation's `updatedAt`/`lastThreadOrderAt`; a kill between the two left the
  rows in and the order out, and sending again added no row so nothing ever noted the order. The order is now noted first, as it is for a room.
  `defect-kill-order-rooms-paths.log` is that old order put back (2 of 6 fail).
- Not masked: nothing but each side's own folder, which is written `<dir>` as everywhere; after a restart or a cross-open, rows written before it name the
  folder the server then had, so the test scrubs every earlier folder of both sides.
- Red: `red-rooms-paths.log` (the build before: 136 of 1500 served, none of them changed). Green: `green-rooms-paths.log`, 6 of 6. Planted defects:
  a tag after a text line left alone (`defect-paragraph-tag-rooms-paths.log`, 2 of 4 corpus tests fail), a block moved when any line is a tag
  rather than all (`defect-block-any-rooms-paths.log`, 4 of 4).
- Found, not mine to change: `workspace_backup/paths.rs` (`RestorePaths::tags`, for restoring a backup) rewrites a tag that stands between blank lines
  without tracking HTML blocks that run across blank lines (`<pre>`, `<script>`, `<style>`, `<textarea>`, a comment); for `"<pre>\n\n<attached-image path=\"<source>/…\" />\n\n</pre>"` Node
  moves nothing and that code moves the path. This slice's machine refuses any such line. Not run against Node.

## Slice 6: a Windows sender's folder in a row's paths

- Pinned Node's `restorePaths(source, destination)` reads a source matching `WINDOWS_ROOT` (`X:\` or `X:/`, or `\\host\share…`) with its case folded, both
  separators as `/`, one trailing `/` of the root removed, and a path below it only if the rest passes `validRelative`; `join(destination, rest)` follows.
  `cloud_send/restore.rs` (`Paths`) now does this: `windows` is the same pattern, `inside` compares by UTF-16 units with `to_lowercase` for a Windows folder
  (a slice that cuts a surrogate pair matches nothing, as in Node), one trailing `/` only is removed from the root (the earlier code removed all), and a POSIX
  folder that holds a `\` is read the same way Node reads it. `restorePaths` is what a send uses; `movedHome` belongs to `restoreWorkspacePaths`, which a send does not call.
- Still refused whole with 501: this server's own folder being a Windows one (a Node server on Windows resolves its folder to a Windows path; this server
  cannot be asked to run as one in these tests, and its folder is a POSIX one by construction).
- `move-rooms-windows.test.mjs`: 14 sender folders (drive letters in both separators, bare `D:\`, `E:/`, UNC with and without a share path, a trailing `\`,
  a doubled `\`, non-ASCII with `ë`, `İ`, `Σ`, combining marks, an astral character, spaces, a POSIX folder with a `\`) × 4 cases (as written, upper, lower,
  alternating) × 37 tails (the folder itself, with a trailing separator, `\` and `/` and mixed below it, spaces, accents, `..`, `.`, `\\`, `//`, `con`,
  `aux.x.y`, `com0`, `com1`, `lpt9.txt`, `a:b`, a trailing `.` or space, a NUL, 4096 characters on and over the limit, `x` glued on, `-other`) = 2072 rows, each
  carrying the path in 5 field shapes (`attachments`, `images`, `fileAttachments`, `file`, `card`, nested), sent from each folder to both servers; both answer 200 and the stored
  rows, registry and bots compare equal. Node moved the path of 795 rows and left 1277; the same rows are equal on formats 2 and 3.
- Same file, per format: 30 rows then 1000 of 2 KB with a tag naming the Windows folder go in over a restart, a `kill -9` (polled on `messages.db`) and each server opening
  the other's folder; whole or nothing, sent again adds nothing. This is the test of slice 5 moved into `move-rooms-rig.mjs` (`keptWhole`).
- Red: `red-rooms-windows.log` (all 4 fail: 501). Green: `green-rooms-windows.log` 4 of 4. Planted: case compare turned off (`defect-case-rooms-windows.log`, 2 of 4 fail), the
  validity check removed (`defect-valid-rooms-windows.log`, 2 of 4 fail). Both defects reach only the field test of each format, which is where they belong.

## Final run, all affected files

`final-all-affected.log`: every `move-*`, `cloud-send-*`, `bot-move-*` and `desktop-readiness` test file on the final tree, release binary, `OMB_TEST_WORKER_BASE=60`:
**503 tests, 500 pass, 3 fail, 0 skipped.** The 3 are `cloud-send-chats` "one owner: every caller gets what pinned Node gives" and `move-files-write`
"only the owner moves files in … one owner" on format 2 and 3. They assert that this server's bot-link sign-in guard omits `cache-control` and
`x-content-type-options`, and it now sends them; none of the diff of this work touches `protocol.rs` or the guard, and the same 3 fail with the same
messages on the merge base (`base-headers-cloud-send-chats-move-files-write.log`, 36 of 39 pass there; built from a detached worktree of the merge base with its own target dir).
They are left as they are: the guard belongs to another slice.

`move-chats-adopt` "a kill -9 while many conversations take settings…" passed on both formats in this and every other run of this work (it did not fail once in my runs),
so its earlier failure under load could not be caught and its cause is unknown.

Two tests of older refusals were removed because those cases are now served and have their own tests: "tags in the text" in `move-chats-merge` (that fixture's sender
folder is its own, so nothing moves and both servers agree) and "a narrower audience floor" in `move-rooms-made` (slice 3).

## Masks, all of them

- Slice 1/2 (`unclock`): a made room's `createdAt`, its `setupCompletedAt` when marked set up, and its first task's `createdAt`/`updatedAt` while they equal that
  reading — Node takes `Date.now()` for them; each is checked to be after the test began before it is replaced.
- Person keys `p_…` of the phone's session (`unkeyed`): each server derives its own from its own secret.
- `/api/bots` `cursor` (slice 3): a per-server counter.
- The folder of each side is written `<dir>` (`dirless`), and after a restart or crossing, every earlier folder of a side.
- Slice 5: the `parentId` of a stored row's JSON, which names the newest row before it and so differs where one server refused an earlier text of the corpus.
- Nothing else is masked, and no comparison was loosened.
