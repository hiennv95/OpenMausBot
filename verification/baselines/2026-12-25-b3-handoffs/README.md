# Hand-offs: waiting note, `closesAt`, notices, result files across places

Trạng thái: **đã viết, chưa so với Node**. No comparison has been run.

## What is written

- The 30-second waiting note for a hand-off held behind an earlier turn or a full bot.
- Archiving of a closed work thread (`openedBy.closesAt`) once nothing there waits on the person.
- One-way hand-offs (`reply: "none"`), their "Send failed" line, and a notice back into the thread that sent one.
- Result files of work done for another place, sent with the result (kept for the place that dials, pushed to the
  place that was dialed).

## Still refused, nothing written

- Hand-offs inside rooms: this server runs no bot turn in a room.
- Pictures with a hand-off: a Claude turn here takes no image input.
- `answers`: no teammate can be parked on a question here.
- `thread: "new"` with rework of other threads, and posts.

## Differences

- The line "Queued for @bot behind your answer..." is not written.
- Server lines are English only.

## Run so far

`cargo check --all-features --all-targets`; unit tests `--bin omb-backend closing` and `--lib bot_link
cloud_send::automations`.

## For the final run

`backend/rust/tests/differential/`: `coordinate-waiting.test.mjs` (new), `coordinate-handoff`, `coordinate-many`,
`coordinate-stop`, `coordinate-status`, `coordinate-rework`, `coordinate-held`, `bot-link-file`, `bot-link-dial`,
`bot-link-sync` (`.test.mjs`).

No comparison sends result files between two places.

- Desktop: `openmausbot:link-commands` goes from `electron/rust-server-child.mjs` to the Rust server as the line Node is
  sent; every other bridge still throws. Checked with `node --test electron/rust-server-child.node-test.mjs` (stand-in
  child, not the real server). What the server does with it: `handoff-run-edges.test.mjs`, not run.
