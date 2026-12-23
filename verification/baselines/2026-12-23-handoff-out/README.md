# Work that crosses a link between the person's places: what Rust does, slice by slice

Pinned Node server v0.1.213 (commit 7e949472). Rust runs hand-offs only with `OMB_CLAUDE_DISPATCH=1`; the default build
is unchanged. Run from the repository root through `node verification/with-upstream.mjs node --test <file>`, with
`OMB_RUST_BIN` naming the binary under test. Paths in the logs show the account's home as `~`.

## 1. What the last slice left without a test

Test file: `backend/rust/tests/differential/handoff-run-edges.test.mjs` (formats 2 and 3 where the work touches a
thread store; 9 tests). The rig gained `startHold`: the engine process waits on a pipe before it runs, so a test acts in
the moment a turn has begun and no engine has answered (no sleep).

| Case | Result |
| --- | --- |
| A stop that arrives as the turn starts (engine started, nothing answered) | Rust equals Node: the far place gets `result` stopped, both rows cancelled, no engine prompt, nothing left live. Already green on the parent binary. |
| A bot held by a move (hold set before the hand-off arrives) | Rust equals Node: the place is told "<bot> is moving to Acme. It's ready there in a moment." and nothing starts. Already green. A bot that is answering cannot be held (409 "answering"), so a hold never meets work that waits; there is no such test. |
| A line on the parent port longer than 8192 bytes | Takes every grant back and ends reading: a later grant is ignored until the server restarts. Pinned by the test (green on the parent binary). |
| A line that is not JSON | Changes nothing, as Node's `receive` (a message that is not the desktop's word returns false). The earlier README said an unreadable line took the grants back; that was wrong, only a line that is too long, or the port closing, does. |
| A grant taken back while work waits | **Defect found and fixed.** The grant was read only when the hand-off arrived; work already waiting still started after the person withdrew it. Now work starts only while its place is let run commands (same reading as at arrival); otherwise its child fails with the engine refusal and the far place gets `result` failed with those words. |
| A waiting child that failed at launch left its root `waiting` for ever (also the paused-bot path) | **Defect found and fixed:** after a refusal at launch the queue is looked at again, as it is after a turn ends, so the root settles. `handoff-run-stop`'s pause test now checks that no row stays live. |

### What the desktop sends, and what a Rust backend must receive

Test (same file): `what the pinned desktop sends over the parent port is read by Rust as the pinned server reads it`.
It runs `electron/link-commands-fact.mjs` itself (`createLinkCommandsFact`, `observe` and `serverStarted`, no Electron
window; the file is identical at the pinned commit), takes the message it would post for 14 summaries of the person's
sharing (nothing, `{}`, terminal on and off, paused, `serverCommands` with strings, non-strings, empty strings,
duplicates, a string instead of a list, one place, three places), feeds that message to pinned Node's
`createLinkLimits(...).receive` and `commandsOff`, and sends the same line to Rust over its stdin. For each message the
three places (two computers and a server) are handed work; Rust takes it exactly when Node would not confine it. Not
covered by a live probe: a Cloud as the source (Rust cannot be linked to one as an accepting place); there the test
asserts Node's answer equals `on && places.cloud !== false`, which `desktop.rs`'s unit test holds Rust to.

What the desktop must do for a Rust backend to receive it (today it does not):

- `electron/rust-server-child.mjs` `spawnRustServer`: `child.postMessage` throws for every message but
  `openmausbot:desktop-mutation-token`, and `RUST_MISSING_BRIDGES` lists `openmausbot:link-commands` as having no
  receiver. `createLinkCommandsFact.send` catches the throw and logs `link commands fact sync failed`, so the server is
  never told and holds every place off (the fail-closed default). To deliver: write `JSON.stringify(message) + "\n"` to
  the child's stdin for that type, as for the owner message, and drop the entry from `RUST_MISSING_BRIDGES`.
- It must send the line again whenever the server starts (the desktop's `serverStarted()` does) because Rust forgets
  grants when it restarts.
- A line must stay under 8192 bytes: about 400 servers at `"s<8 hex>":true,` each. Longer, and Rust takes every grant
  back and stops reading.
- No other bridge is needed for this slice.

### Runs (slice 1)

- `edges-red.log`: the new file against the binary of the parent commit: 9 tests, 7 pass, 2 fail (the grant taken back, both formats). The other cases pass already: they pin behaviour the last slice had without a test.
- `edges-green.log`: this commit, `handoff-run-edges`, `handoff-run-stop` and `handoff-run` together: 47 tests, 47 pass, 0 skipped.
- `edges-defect-grant-not-checked.log`: the grant check at launch disabled: 7 pass, 2 fail (the same two).
- `gate-slice1.txt`: `cargo fmt --check` clean; clippy `-D warnings` clean for the default, `--all-features --all-targets` and `--no-default-features --all-targets`; `cargo test --bin omb-backend` (through the pinned oracle) 1 test and the library's 291 pass, 1 ignored; `cargo test --lib` 264 pass, 4 ignored; the differential set (`handoff-run`, `handoff-run-stop`, `handoff-run-edges`, `bot-link-*`, `runtime-record`, `bot-move-states`, `desktop-readiness`, `conversation-writes`, `verification/mobile-standalone-baseline`): 454 tests, 447 pass, 2 fail (`paired` and its parent), 3 skipped (not named by that run; see the next slice's gate, which names them).

## 2. Files that cross a link

### Files over a link this place asked for (done)

Test: `backend/rust/tests/differential/handoff-run-files.test.mjs` (4 tests, formats 2 and 3). A scripted far place
(identity, a sync that answers with the frames the test sends, and `GET /api/bot-link/file`) stands in for the place that
answers. Pinned Node and Rust each ask it as a computer would.

- Work that names a file now gets it: Rust asks the far place `GET /api/bot-link/file?id&way=sent&index&name` with the
  link's token (no redirect, no other header but `origin`), takes it only at exactly the size the frame said, keeps it in
  the spool with mode 0600, then records and runs the work. The requests, the result frame (`ok`, `outcome`, `text`) and
  the turn count equal Node's, and the turn is told the file's name.
- Refused in words, nothing started (stricter than Node, which asks again later): a file the far place does not hold (404), one at another size (a shorter body, or a
  longer one, which stops the read at the declared size), and one declared over 100 MB (never asked for). The bytes of
  refused work do not stay in the spool (also fixed for work refused for any other reason: before, only a refusal made when
  the frame was taken removed them).
- The lease is not held while a file is fetched: it is taken to read the link's address and token, released, and taken
  again to record the work. The token never reaches a log, a row or an answer (errors are fixed words).
- Not done: Node's second attempt later for a file that could not come yet; Rust refuses at once.
- Added at the merge: work whose link is turned off while its file is on the way never starts, even if the same place is linked again before the file arrives, and its bytes are removed. Before,
  it ran under the new link (red on both formats, `work that is stopped, or whose link is turned off, …`). Nothing is fetched for a place that may not have work run here. A cancel while a file is on
  the way was already answered as Node does.
- Kept after the work: the file stays in the spool until the day's sweep or the link ends (Node moves it into the
  attachment store). The turn is told the spool path.

### Files a bot attaches to its answer (not done)

Rust has no `attach_file` call in its agents server (`harness_mcp` lists the tool in the catalog; nothing runs it), so no
bot turn here can attach a file, and there is nothing for a `result` frame to carry. `GET /api/bot-link/file` for a
returned file still answers 404 "that file is no longer kept", as the earlier slice says. Sizes, limits, resend and
removal of returned files have nothing to be compared with until a turn can attach one.

### Logs (slice 2)

- `files-red.log`: the new file against the binary of the parent commit: 4 tests, 0 pass (the far place is never asked).
- `files-green.log`: this commit: 4 of 4, 0 skipped.
- `files-defect-no-pull.log`: the files are not asked for: 0 of 4 pass. Reverted.

## 3. Work handed out (not done: Rust has no coordinator for any hand-off a bot gives)

Nothing in this slice was built, and nothing is advertised. What I found in the code, so the next slice starts from the
facts:

- `harness_mcp::agents_call::call` answers only `list_bots`, `list_rooms`, `tool_result_read` and `session_search`; it
  returns `None` ("this backend has not ported the tool") for every other tool of the catalog, `coordinate_bots`,
  `assignment_status` and `attach_file` included. The catalog still lists them, so a bot sees the tool and the call is
  not served. This holds for a bot of this place as much as for a far one: **Rust has no coordinator for any
  `coordinate_bots`**, not only the ones that cross a link. A hand-out is therefore not an extension of the link code: it
  needs the whole path below first.
- `runtime_record` writes the assignment rows of work taken in (root, queued child, start, settle, stop). It has no
  writer for the requester side of a hand-out (a root that waits on a child that lives elsewhere, the stand-in's row,
  the `waiting`, `woken` and inbox rows Node writes when the far result arrives, `rework`, `cancel` from the asking turn).
- The requester has to be resumed with the result: Node starts a new turn of the asking bot when the result arrives
  (`runtime-coordinator.ts` `dispatch`, `wake`). Rust's `claude_dispatch` starts a turn only for a person's message or a
  hand-off taken in; it has no "resume this thread with this result" entry.
- The stand-in bots Node shows (`store.standIns`, `host/linked-roster.ts`, `host/stand-in-guard.ts`) are rows in the
  roster that carry a far bot's address (`link-<place key>-<bot id>`); Rust's roster writer has none, so no bot here
  can name a far bot, and `list_bots` does not list one.
- The frame going out (`handoff`, with `files` pushed by `PUT /api/bot-link/file` first), the wait, a `cancel` frame,
  the result arriving into the asking row and the link ending under it all need the outgoing queue of
  `bot_link_sync::Live`, which today carries `result`, `refuse` and `hello` frames only.
- Where a hand-out meets a link that is lost, ended, or a far place that refuses, Node ends the child row and tells the
  asking bot; Rust has no row to end. Restart while waiting: Rust resumes no turn (registered), so the row and the
  person's chat would stay as they were. No test, because no hand-out exists to restart.

What the person and the far place see today: a bot here cannot give work to a far bot, so nothing waits and no row is
left without an end; the work a far place gives here keeps ending as the earlier README says.

## 4. Rooms (not done)

A hand-off for a room's turn and a far bot in a room stay refused in words (`ROOM`: "This server does not run a room's
turns for another place, so it was not started."). They need slices 2 and 3 first. Bots at levels other than Ask, and the
Chief of Staff, stay refused (Rust cannot confine a turn, #9726); nothing a far place may run was widened.

- `gate-slice2.txt`: `cargo fmt --check` clean; clippy `-D warnings` clean on the three feature sets; `cargo test --bin omb-backend` (1 test and the library's 291; 1 ignored) and `cargo test --lib` (264; 4 ignored) pass through the pinned oracle; the differential set (the slice 1 list plus `handoff-run-files`): 458 tests, 449 pass, 4 fail, 3 skipped. The failures are `paired` and its parent (expected) and one `bot-link-dial` test, "another place at the address gets nothing", format 2 only, which counted 15 requests where it expected 1 while other agents loaded the machine; `bot-link-dial` alone, right after: 81 of 81, and the same test passed on format 3 in the same run and in both formats in the slice 1 gate. Not explained beyond load; the test now names the requests it got. The skipped three are `Claude backend peak RSS on a 12 MiB tool result is logged` and the two `bot creation defaults, validation, greeting and Node reopen` tests (formats 2 and 3), skipped by their own files.

## Merged with the chat writes (macOS, Rust 1.100.1)

- Rust without Node: 689 pass, 0 fail. All features with pinned Node: 790 pass, 0 fail. Clippy clean on the default, `--all-features` and `--no-default-features` sets.
- Move, cloud-send, bot-link, hand-off, desktop-readiness, conversation-writes and the mobile baseline: 706 tests, 698 pass, 3 fail, 2 todo, the rest skipped. Two failures are `paired` and its parent, red until B3 is whole.
  The third was `handoff-run` "work another place hands over runs…" on format 2: the test read the root between its `completed` and its `reportedAt`, which Rust writes one after the other. The test now waits
  for both; that test then passed five runs in a row on both formats.
- Not run: Linux, fuzz targets.
