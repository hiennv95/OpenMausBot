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
