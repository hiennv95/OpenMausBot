# Chat merge: evidence

## Step 0: text lengths and the model copy a task keeps

- Zod 4.6.7 counts `.min()` and `.max()` on a string in code points. `units` in `bot_link.rs` (used by the link's names, ids, tokens, origin, session and frame text) now counts code points; `summary` in `bot_link/run.rs`, which is Node's `.length`, keeps UTF-16. `move_mcp.rs` and the `cloud_send` files already counted code points.
- `bot-link-local.test.mjs` carries four new requests: a name of 120 and 121 emoji, a place id of 200 and 201 emoji. It fails on a UTF-16 build and passes on this one (`text-lengths-and-model-copies-red.log`, `-green.log`).
- A task's copy of its bot's model, which Node clears on the first boot of a folder with no `thread-model-copies-cleared` marker, was listed by `GET /api/cloud-send/chats` and `rows`. It is cleared now when the marker is missing.
- The fixture copies a seeded folder for Node without its boot markers, so Node clears the copy at boot and Rust's folder keeps its marker. `move-chats-settings.test.mjs` removes Rust's marker, and now seeds the bot's own model on the main task instead of a model of the task's own.

`move-chats-settings.test.mjs` fails (12 failures) before the change and passes 18 of 18 after.

## Step 1: `POST /api/cloud-send/chats` adds rows to a conversation both sides have

- `cloud_send/merge.rs` is Node's `mergeThread` (turns interleaved by the time of their first row, parents relinked, the active leaf), and `merge_property.rs` runs 3000 generated pairs of threads through Node's own function and this one (`merge-green.log`).
- `workspace/writable/cloud_merge.rs` writes the rows, their relinks and the leaf in one `messages.db` transaction (`MessageWriter::merge_rows`), then the task's `updatedAt` and `lastThreadOrderAt` in the registry (`note_bot_thread_activity`), then refreshes the snapshot and tells open apps with one `bot` frame. It runs under the workspace lease and holds neither it nor a transaction while the body is read.
- `move-chats-merge.test.mjs` compares Rust with Node row for row (`messages.db` including the order of keys inside the JSON, `thread_state`), `GET /api/bots`, `GET /chats` and the frames open apps get, on formats 2 and 3, for every caller of each server shape, for a repeated send, after a restart, after `kill -9` and with each opening the other's folder.
- Still answered 501 in words, whole and with nothing written: a room this server lacks, rows in a room, paths in the text as `<attached-...>` tags, Windows folders, and times that are not whole numbers.
- Deliberate defects (`merge-defects.log`): not relinking rows, and breaking the tie rule of the interleave.
- A first version kept the writer inside the `Workspace`, which made the workspace own itself and left the lease file behind on exit; `desktop-readiness.test.mjs` caught it (`... without writing it`). The workspace now keeps only the history and the writable part.
- `bot.unread` is not recomputed by a send on a server whose bots are not stored (Node recomputes it in `patchBot`); no case reaches it.

## Step 2: a conversation the sender has and this server lacks (bot conversations)

- `decide` in `cloud_send/sends.rs` makes a conversation when the owning bot is here, the thread is in no home, it is a task and no row of it is held. The task is Node's `carriedTask`: the sender's keys in `BOT_TASK_KEYS` order, `projectId` only when the bot has the project, `updatedAt` the later of `createdAt` and the newest row, `lastThreadOrderAt` only when a row moves the thread to the top, `resumeCursors: {}`, `unread: false`. A conversation with a thread but no task, or a room, still answers 501.
- `registry::append_carried_task` puts the task at the end of the bot's list (format 3: a `threads` row with the next `seq`; format 2: the whole `bots.json`, `unread` recomputed). `cloud_merge::add_task` then writes the rows and leaf in one transaction, pushes the task into the snapshot and tells open apps with one `bot` frame before the rows are in, as Node does. The task has no `busy` or `activity` key on the wire, as in Node.
- An existing conversation whose task is `outside` keeps the flag and the registry write that follows it (`note_bot_thread_activity(.., outside)`); a send of one is served now.
- `move-chats-fresh.test.mjs` (32 tests): answers, `messages.db` row for row, registry records (`bots.json` / `threads` with `seq`), `/api/bots`, `GET /chats` and SSE frames equal to Node on formats 2 and 3; the same send again; two conversations in one send; every task key; unknown projects and null keys; order rows; attachments; a bot that is absent, a conversation sent as removed, another owner's bot; every caller of the three server shapes; restart, `kill -9` and each opening the other's folder; `kill -9` while 1200 large rows are being written (polled on the registry, no sleep), then the send again. Red before the change: 22 of 22 fail (`red-chats-fresh.log`; the 10 caller, restart and kill tests were added after). Deliberate defect, the task put at the front of the list: 32 of 32 fail (`defects-chats-fresh.log`).
- `move-chats-send.test.mjs`, `move-chats-merge.test.mjs`: the cases that expected 501 for a fresh conversation and for `outside` now expect Node's answer. The whole set `move-*`, `cloud-send-*`, `bot-move-*`, `desktop-readiness`: 351 tests, all pass after the fix of one test that sent a fresh line of the owner from a phone (that needs the owner's stamp, which the next step adds).
- Fuzz: `cloud_send_bodies` runs `carried_task` on every task of a sent body and asserts it never carries `busy`, `activity` or `turnStartedAt`, and `unread` is false.

### Differences from Node

- The tests mask `mainThreadKept` in `bots.json`: Node writes it for every bot on its first save, Rust for the bot it saved (as `bot-arrive.test.mjs` already masks).
- A send killed after the task was stored and before its rows are: the rows are not there, Node's own send has the same window. Sending again adds them as rows to a conversation both sides have (`conversations: 0`, not 1, in its answer).

## Step 3: the owner's stamp, and `POST /chats/owner`

- Node's `cloudSendOwner` gives, for an admin session on a one-owner server that is not the computer's own window, `{ person: personKey(session), name: profile.name.trim() || "User" }`; the desktop's own window gets `here` and nothing is stamped. `personKey` is `p_` and the first 22 characters of the base64url SHA-256 of `email:<trimmed lower-case address>`, or `session:<id>` when the session has no address. Rust reads the same: `SessionRead::person_key` (the key `standalone_sessions` already made), `History::person` for the name.
- `chats::stamped` is `ownerStamp`: a user line with no sender, ask, aside or relay, not sent by the API and not a routine, webhook or app-event prompt, gets `sender: { name, id }`; a card answered by a person in that computer's window (no `answeredBy`, or `loopback`) gets `answeredBy: { kind: "session", name, person, via? }`. A send stamps its rows before they are merged, as `addSentChats` does; `POST /chats/owner` replaces the stored rows named (`replace_rows`, one transaction), then tells open apps with a `message.patch` frame per row, in the order Node patches them (each conversation's ids sorted inside chunks of 200).
- The caller is the owner only when `own_home::owns` says so: one owner, and a session address, if it has one, is the one admin's (Node's `ownServerOwner`). That check is new here; the bot-move size route still passes no address.
- `move-chats-owner.test.mjs` (24 tests, formats 2 and 3): a send from the phone makes a conversation, adds rows to one both sides have, repeats, and from the desktop's window stamps nothing (22 kinds of line and card, incl. `sender: ""`, `ownerRoutineId`); `/chats/owner` with ids out of order, twice, unknown, in two conversations, with a duplicated conversation entry; every caller of the three server shapes; restart, `kill -9` and each opening the other's folder; `kill -9` after 3600 lines are marked; a room. Compared: answers, `messages.db` row for row, registry, `/api/bots`, `GET /chats`, frames. Each side's person key is written `<owner>` by hashing its own session id. Red on the build before the change: 18 of 24 fail (`red-chats-owner.log`). Deliberate defect, `relayed` dropped from the line test: 12 of 24 fail (`defects-chats-owner.log`).
- The earlier suites run: `move-chats-*` 90, the others 108 (one `move-freeze` test failed once in a parallel run and passed alone, 24 of 24), `bot-move-*` 121, Rust unit tests 285.

### Differences from Node (step 3)

- Marking a line of a room answers 501 in words with nothing written (rooms come later); Node marks it.
- Node patches row by row; Rust writes all rows of one request in one transaction, so a `kill -9` leaves all or none.
- Node's `stamped` hook (a cache of which conversations hold only the owner's lines) has no counterpart: Rust keeps no such cache.
- No test signs in with an address (the fixture cannot): `owns` for a session with an address is covered only by reading.

## Step 4: `POST /chats/settings` for bot conversations

- `settings::adoptions` is Node's `adoptConversationSettings` for a bot conversation: a setting its task lacks takes the sender's (`snoozedUntil`, `projectId` when the bot has the project, `approvalMode` with `autoApprove` true only for `auto`). `registry::adopt_task_settings` saves them in Node's field order (`projectId`, `approvalMode`, `autoApprove`, `snoozedUntil`) and, for a routine's task, `unread: false`; then `cloud_merge::adopt` changes the snapshot and tells open apps with one `bot` frame per conversation. Each conversation is saved on its own, as Node's `patchTask` does; the whole request is decided before the first is written.
- Approval: `ask`, `auto` and `full` are allowed on every engine; `edits` only when the conversation's model (its own, else its bot's) names an instance that the configuration lists with one of the six drivers that have it (`approval-mode.ts`), read from the same `config.json` fleet as `/api/instances`.
- Refused in words, whole, nothing written: a model for a conversation that lacks one when the instance is configured with a driver Node has built in. Node sets it only if the instance is alive in its registry (`registry.get`), which also needs the driver to accept its configuration; Rust has no registry of started engines, so it cannot tell a live instance from one Node keeps as a shadow. A model for an instance that is not configured, or whose driver does not exist, is skipped as Node skips it. A room's `turnTimeoutMinutes` and `audienceFloor` stay 501 until rooms are served. If the configuration cannot be read, a model is refused and `edits` is not granted.
- `move-chats-adopt.test.mjs` (14 tests, formats 2 and 3): each setting alone and together, in conversations that have them, a routine's, another bot's and one nobody has; an unconfigured model; `edits` with and without its engine; two entries for one conversation; the refusal of a configured model with nothing written; every caller of three server shapes; restart, `kill -9`, each opening the other's folder; `kill -9` while 14 conversations are being set (polled on the registry), then the same send. Compared: answers, rows, registry (`bots.json`, `threads` with `seq`), `/api/bots`, `GET /chats`, frames. Red on the build before: 12 of 14 fail (`red-chats-adopt.log`). Deliberate defect, `autoApprove` inverted: 12 of 14 fail (`defects-chats-adopt.log`).
- Also run: `move-chats-*` and `cloud-send-*` (181 tests), Rust unit tests 286.

### Differences from Node (step 4)

- A model Node would set is refused (above); this is the main thing not served.
- `edits` is judged from the configuration; Node judges from its registry, which also holds a hosted or managed fleet. On a server like this one they list the same instances.
- A routine's task: the test sets `routineRunId` only; Node's `JS` truthiness of other values (0, false) is not mirrored beyond null and the empty string.

## Step 5: rows into a room both sides have, and the owner's lines in a room

- A send's rows for a room's conversation both sides have are added as for a bot's (`sends::decide`, `Merge.room`). `registry::note_room_thread_activity` gives the room's task row the newest `updatedAt` and `lastThreadOrderAt` Node works out; `cloud_merge::add_to_room` does it before the rows, so a stop between the two leaves nothing for sending again to miss, then changes the room in the snapshot and tells open apps with the one `group` frame Node sends (no `message` frames). `POST /chats/owner` marks a room's lines too (`message.patch` frames, the room's shown rows replaced).
- A turn that is running in a room waits as a bot's does (`busyBotId` on the room puts its main and every task thread in `waiting`). Proof is a unit test only: the default Rust build has no route to send into a room, so a room turn cannot be made to run there; a differential test of it was tried and removed.
- Still 501 in words, whole request, nothing written: a room that lists no conversation, a conversation of a room that this server lacks (`FRESH`), a room not here, paths (slice 5).
- `move-chats-rooms.test.mjs` (24 tests, on formats 2 and 3; format 2 keeps the room's tasks inside `groups.json`, written through the same file writer the rooms' member changes use): rows after the newest, again, rows older than the newest, between held ones (relinked), key order and routine tags, two conversations of one room, a turn-ending row that moves the thread to the top, the three server shapes across every caller, restart, `kill -9`, each opening the other's folder, `kill -9` while four conversations of 40 rows each are added (polled on `messages.db`) and the same send again. Compared: answers, rows, registry (`groups.json`, thread rows), `/api/bots`, `GET /chats`, frames. `move-chats-owner.test.mjs` gains two tests: a room's held lines marked by `/chats/owner` on both formats, and the owner's phone's send into a room. Red on the build before: 14 of 37 fail (`red-chats-rooms.log`, format 3 only), and with format 2 added 12 of 24 fail (`red-chats-rooms-format2.log`). Defect, a room's `lastThreadOrderAt` not kept: 11 of 13 fail (`defects-chats-rooms.log`); and on both formats 22 of 24 (`defects-chats-rooms-format2.log`).
- Also run: `move-chats-*` (173), `move-state/size/freeze/copied`, `cloud-send-chats/gate/files`, `move-files-write`, `desktop-readiness` (108), `bot-move-*` (121), Rust unit tests 288.

### Differences from Node (step 5)

- `groups.json`'s `threadsIn.generation` is left out of comparisons, as the bots' is: Node does not change it when a room's times move in place, Rust's roster save does.
- Node writes the repaired times of every task into the registry at its first boot; Rust only repairs them in memory until the row is touched, here or by anything else. The fixtures save each room's tasks after seeding so both start alike; a row Rust touches takes the same times Node would have written.
- The owner's person key is a hash of the session, which differs on each server; the caller-matrix test reads it as `<owner>` on both.

## Step 6: a room's time limit from a send

- `POST /chats/settings` for a room's conversation: a `turnTimeoutMinutes` its task lacks takes the sender's (`settings::adoptions` as Node's `adoptConversationSettings`, `registry::adopt_room_turn_timeout`, one `group` frame for each). An `audienceFloor` of `null`, `"everyone"` or the room's own value changes nothing in Node and here; any other floor is refused in words, whole request, nothing written, because Node narrows it with rules (`narrowestAudience`: who an address list leaves out) that this server does not have. A room's own turn that is running is not in this request: the settings are not rows.
- `move-chats-rooms.test.mjs` gains one test on formats 2 and 3 (26 in all): no entries, a limit the conversation has, floors that change nothing, a limit it lacks, the same again, an unknown thread beside a bot's conversation, and the refusal of a narrower floor beside a valid limit. Compared: answers, rows, registry, `/api/bots`, listing, frames. Red on the build before (`red-chats-room-limit.log`): the two new tests fail, the 42 others pass. Defect, the limit stored one minute too long: 2 of 26 fail (`defects-chats-room-limit.log`). `move-chats-settings.test.mjs` now expects the refusal for a narrower floor, not for any floor.

### Differences from Node (step 6)

- A floor that narrows a room's audience is refused (above), where Node narrows it.

## Found at review

- A turn that runs now is known to the server, not to its stored records, and the send read only the records: rows could join a conversation in the middle of its turn, where Node answers `waiting`, and `GET /chats` never said
  `busy`. `move-chats-busy.test.mjs` (formats 2 and 3, a held engine) timed out waiting for Rust's `busy` before the fix and passes after it.
- A send that names a conversation or a row twice is refused whole with 501 before anything is written. It would have failed after the first of the two was stored.

## Merged with the wake turn (macOS, Rust 1.100.1)

- Rust without Node: 696 pass, 0 fail. All features with pinned Node: 798 pass, 0 fail. Clippy clean on the default, `--all-features` and `--no-default-features` sets; oxlint clean.
- Move, cloud-send, bot-move, bot-link, hand-off, coordinator, desktop-readiness, conversation-writes and the mobile baseline: 831 tests, 822 pass, 4 fail, 2 todo, the rest skipped. Two failures are `paired` and its parent, red until B3 is whole. The other two
  are one start of pinned Node in `bot-move-rest` ("verification fixture roster differs from its seed") and its parent.
- That start failed now and then in earlier runs too. The likely cause, not proven: test files that ran side by side picked the same port, since only vitest's workers had ports of their own, and the check then read another test's server. Node's test workers now have their own as well.
- Two more tests were unsteady and now wait for what they need: the frame of the earlier step in `bot-move-rest`, and an emptied `tmp` folder in `cloud-send-files`.
- `bot-move-rest`, `cloud-send-files` and `cloud-send-gate` then ran eight times: seven clean, one failure on that `tmp` folder, before its fix.
- Not run: Linux.

## Merged with new conversations, the owner's stamp and settings (macOS, Rust 1.100.1, 2026-12-24)

- Rust without Node: 699 pass, 0 fail. All features with pinned Node: 800 pass and 1 fail, `settings_status`, for want of a free test port; it passes since the range below. Clippy (three sets) and oxlint clean.
- Same differential group: 901 tests, 894 pass, 2 fail (`paired` and its parent), 2 todo, the rest skipped.
- Giving each test worker its own ports had left a worker too few for a file that starts a server per test: two runs failed 58 and 61 tests on "no free port block". The default range in `server/testing/ports.ts` is now 12,000 ports wide.
- Fuzz, 60 seconds each: `cloud_send_bodies` 381,891 inputs and `coordinate_input` 416,964, no crash.

## Merged with a room's rows and time limit, on top of the hand-off (macOS, Rust 1.100.1, 2026-12-24)

- Rust without Node 704 pass, 0 fail; all features with pinned Node 806 pass, 0 fail; Clippy (three sets) and oxlint clean.
- Differential group: 973 tests, 964 pass, 4 fail, 2 todo, the rest skipped. The fails are `paired` and its parent, and "a bot that
  arrives changes for phones and the app with the same frames" (`bot-move-rest`, format 2) and its parent: Node's stream
  held one `notify` frame before the bot's, Rust's none. The file then passed 6 of 6 alone (50 tests each). Where that frame
  comes from is not known; the comparison is unchanged.
- `move-chats-adopt`, whose kill -9 test had failed once under load, passed 12 of 12 (14 tests each); that cause is not known either.
- Fuzz, 60 seconds each: `cloud_send_bodies` 417,662 inputs and `coordinate_input` 437,036, no crash.
- Not compared: a send into a room while its turn runs (unit tests only; the default build cannot start a room's turn).
