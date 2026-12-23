# Chat merge: evidence

## Step 0: text lengths and the model copy a task keeps

- Zod 4.6.7 counts `.min()` and `.max()` on a string in code points. `units` in `bot_link.rs` (used by the link's names, ids, tokens, origin, session and frame text) now counts code points; `summary` in `bot_link/run.rs`, which is Node's `.length`, keeps UTF-16. `move_mcp.rs` and the `cloud_send` files already counted code points.
- `bot-link-local.test.mjs` carries four new requests: a name of 120 and 121 emoji, a place id of 200 and 201 emoji. It fails on a UTF-16 build and passes on this one (`text-lengths-and-model-copies-red.log`, `-green.log`).
- A task's copy of its bot's model, which Node clears on the first boot of a folder with no `thread-model-copies-cleared` marker, was listed by `GET /api/cloud-send/chats` and `rows`. It is cleared now when the marker is missing.
- The fixture copies a seeded folder for Node without its boot markers, so Node clears the copy at boot and Rust's folder keeps its marker. `move-chats-settings.test.mjs` removes Rust's marker, and now seeds the bot's own model on the main task instead of a model of the task's own.

`move-chats-settings.test.mjs` fails (12 failures) before the change and passes 18 of 18 after.
