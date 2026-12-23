# B4 history differential evidence (2026-12-22)

Test file: `backend/rust/tests/differential/history.test.mjs` (16 tests; formats 3 and 2).

| Log | What it is |
|---|---|
| `red-raw.log` | The tests against the binary built before this work (attachments, export, direct-phone edit and choose-version, message file route missing): 4 pass, 12 fail. Cut to about 150 KB. |
| `green-raw.log` | The tests against the final binary: 14 pass, 2 fail. The two failures are the fork tests: Rust has no `POST /api/bots/:id/tasks/:thread/forks`. |
| `mutant-raw.log` | Defect 1 (image upload asks for admin scope): the two write tests fail. |
| `mutant-file-raw.log` | Defect 2 (the secret-folder refusal removed from the message file route): the message file tests fail (403 became 200). |
| `related.log` | conversation-writes, search-reads, snapshot-resume, task-writes, task-select, bot-link, bot-link-local, bot-link-pair on the fork build: 400 tests, 395 pass, 0 fail, 3 skipped, 2 todo. The three skips are the same as before the fork: Claude peak RSS log, and bot creation on formats 3 and 2 (another agent's work; the binary variable for it is unset). |
| `readiness.log` | desktop-readiness, standalone-network, mobile-direct-baseline on the fork build: 29 pass. `DEFAULT_WRITE_ROUTES` gained `DELETE /api/attachments/{name}`, `POST /api/attachments`, `POST /api/files`, `POST /api/threads/{id}/messages/{message_id}/file` and `POST /api/bots/{id}/tasks/{thread}/forks`. |
| `fork-red-raw.log` | The six fork tests (fork copies, busy refusal, atomic failure, formats 3 and 2) against the build from before the fork route: 0 pass, 6 fail (Rust answers 404 for the route). Cut to about 185 KB. |
| `fork-green.log`, `history-full.log` | The same six tests, then the whole `history.test.mjs` (22 tests), on the final binary: 6 and 22 pass, 0 fail, 0 skipped. |
| `fork-mutant-raw.log` | Defect 3 (the copied history rows are not removed when the roster write fails): both atomicity tests fail ("rows left behind"). Reverted. |
| `unit-fork.log` | Rust unit tests of the fork title rule (`titleFromMessage`). |
| `unit-attachments.log`, `unit-message-file.log` | Rust unit tests of the moved attachments module and of the message file link and tag rules. |
| `clippy-default.log`, `clippy-all.log` | `clippy --all-targets -D warnings`, default and `--all-features`. |

`run.sh <log> [name pattern] [files]` runs the suite; `run-base.sh`, `run-mutant.sh` and `run-files.sh` point it at other binaries or files; `summarize.py <log>` groups divergences by route.

## Not ported, on purpose

- `GET /api/threads/:id/export?format=markdown` answers 501 when a line holds a fenced code block (Node closes an unfinished fence with its Markdown parser); named people and Team Cloud names are not applied.
- Message file route: only a file a user message names in an exact standalone `<attached-…/>` line, or a bot message lists in `attachments`, is opened, from the attachments folder. Files a bot message links from its workspace, folder listings (`listFolder`), folder entries, media links and `?preview=1` answer 501 or 403 here and are served by Node. The tag rule refuses more than Node's Markdown parser does (fences, quotes, lists, indented lines, HTML blocks).
- Forks of a bot conversation (`POST /api/bots/:id/tasks/:thread/forks`) are ported for `messageId`, `latest` and `latest` with `branchLeafId`. A side-question fork (`{side}`) answers 501 with nothing written; room forks (`/api/groups/...`) have no Rust route. A conversation too long for the read budget answers 501 with nothing written. Node also records the starter of a fork made by a phone (`threadStarters`, only used by sign-in members) and refuses forks in Team Cloud threads; neither is ported.
- Node stamps `lastThreadOrderAt` on a fork's task only when it next opens the folder; Rust does the same on its next start, so a live read of a fresh fork lacks it on both sides.

## Stalled clients

`stall-red.log`: the stall test against the build of eac82359 (the message file route took the workspace lease and a read slot before it read the body): both formats time out. `stall-green.log`: the same test on the merged build: pass. The attachment routes were checked and do not have the fault: the upload routes hold a per-upload slot (2, refused with 503 when taken) and a per-upload-id lock while the client sends, never the workspace lease or a read slot; the quota lock is taken per received chunk. The test stalls two uploads and twelve message file posts and then reads, writes and posts as the owner.

## Forks

What the fork tests check, on formats 3 and 2, owner and then each phone: 24 request shapes (bad JSON, wrong types, extra keys, missing thread or message, another bot's thread, a room thread, `branchLeafId` set to a missing leaf, the active leaf and the alternate branch, the same `messageId` twice) answered the same status and body as Node, with the new thread's ID read as `<fork N>`; the fork's messages, a four-message page and the JSON export of every fork equal to Node's; the roster entry (title, origin, approval fields, model, last read message) equal; admin and client phones, a revoked phone, no caller and an unknown token answered like Node (the shared Node check is CLIENT_ALLOW in request-auth.ts:438); deleting an attachment that a fork shares with its source refused alike; a conversation with a turn in flight answered 409 `serverError.forkBusy` by both and forkable once the turn ends; a failing history write (trigger in messages.db) and a failing roster write (trigger in registry.db on format 3, read-only folder on format 2) answer 500 on both and leave no rows, no thread state and the same roster; a later fork works; Rust restarted keeps every fork; Node opening Rust's folder reads the same roster and messages; Rust opening a copy of Node's folder reads the same messages. `{side}` is asked of Rust only (501).

Not tested: a kill between the history write and the roster write (Node leaves the same orphan rows, which no roster names and which a later fork never reuses because thread IDs are new), a phone-made fork under sign-in, a conversation too large for the read budget.
