# B4 history differential evidence (2026-12-22)

Test file: `backend/rust/tests/differential/history.test.mjs` (16 tests; formats 3 and 2).

| Log | What it is |
|---|---|
| `red-raw.log` | The tests against the binary built before this work (attachments, export, direct-phone edit and choose-version, message file route missing): 4 pass, 12 fail. Cut to about 150 KB. |
| `green-raw.log` | The tests against the final binary: 14 pass, 2 fail. The two failures are the fork tests: Rust has no `POST /api/bots/:id/tasks/:thread/forks`. |
| `mutant-raw.log` | Defect 1 (image upload asks for admin scope): the two write tests fail. |
| `mutant-file-raw.log` | Defect 2 (the secret-folder refusal removed from the message file route): the message file tests fail (403 became 200). |
| `related.log` | conversation-writes, search-reads, snapshot-resume, task-writes, task-select, bot-link: 308 tests, 303 pass, 0 fail, 3 skipped, 2 todo. |
| `readiness.log` | desktop-readiness, standalone-network, mobile-direct-baseline: 29 pass. `DEFAULT_WRITE_ROUTES` gained `DELETE /api/attachments/{name}`, `POST /api/attachments`, `POST /api/files` and `POST /api/threads/{id}/messages/{message_id}/file`. |
| `unit-attachments.log`, `unit-message-file.log` | Rust unit tests of the moved attachments module and of the message file link and tag rules. |
| `clippy-default.log`, `clippy-all.log` | `clippy --all-targets -D warnings`, default and `--all-features`. |

`run.sh <log> [name pattern] [files]` runs the suite; `run-base.sh`, `run-mutant.sh` and `run-files.sh` point it at other binaries or files; `summarize.py <log>` groups divergences by route.

## Not ported, on purpose

- `GET /api/threads/:id/export?format=markdown` answers 501 when a line holds a fenced code block (Node closes an unfinished fence with its Markdown parser); named people and Team Cloud names are not applied.
- Message file route: only a file a user message names in an exact standalone `<attached-…/>` line, or a bot message lists in `attachments`, is opened, from the attachments folder. Files a bot message links from its workspace, folder listings (`listFolder`), folder entries, media links and `?preview=1` answer 501 or 403 here and are served by Node. The tag rule refuses more than Node's Markdown parser does (fences, quotes, lists, indented lines, HTML blocks).
- Forks of a bot conversation: no Rust route; the two fork tests stay red.

## Stalled clients

`stall-red.log`: the stall test against the build of eac82359 (the message file route took the workspace lease and a read slot before it read the body): both formats time out. `stall-green.log`: the same test on the merged build: pass. The attachment routes were checked and do not have the fault: the upload routes hold a per-upload slot (2, refused with 503 when taken) and a per-upload-id lock while the client sends, never the workspace lease or a read slot; the quota lock is taken per received chunk. The test stalls two uploads and twelve message file posts and then reads, writes and posts as the owner.
