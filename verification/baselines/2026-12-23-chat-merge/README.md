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
- Still answered 501 in words, whole and with nothing written: a conversation or room this server lacks, rows in a room, a conversation of outside guests, lines the owner wrote when the sender stamps them (the owner's name and person key are not kept here), paths in the text as `<attached-...>` tags, Windows folders, and times that are not whole numbers.
- Deliberate defects (`merge-defects.log`): not relinking rows, and breaking the tie rule of the interleave.
- A first version kept the writer inside the `Workspace`, which made the workspace own itself and left the lease file behind on exit; `desktop-readiness.test.mjs` caught it (`... without writing it`). The workspace now keeps only the history and the writable part.
- `bot.unread` is not recomputed by a send on a server whose bots are not stored (Node recomputes it in `patchBot`); no case reaches it.

## Found at review

- A turn that runs now is known to the server, not to its stored records, and the send read only the records: rows could join a conversation in the middle of its turn, where Node answers `waiting`, and `GET /chats` never said
  `busy`. `move-chats-busy.test.mjs` (formats 2 and 3, a held engine) timed out waiting for Rust's `busy` before the fix and passes after it.
- A send that names a conversation or a row twice is refused whole with 501 before anything is written. It would have failed after the first of the two was stored.
