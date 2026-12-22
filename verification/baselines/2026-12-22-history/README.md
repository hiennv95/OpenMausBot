# B4 history differential evidence (2026-12-22)

Test file: `backend/rust/tests/differential/history.test.mjs` (14 tests; formats 3 and 2).

| Log | What it is |
|---|---|
| `red-raw.log` | New tests against the binary built from the parent commit: 2 pass, 12 fail |
| `green-raw.log` | Same tests against the fixed binary: 10 pass, 4 fail (explicit gaps below) |
| `mutant-raw.log` | One deliberate defect (image upload asks for admin scope), "every history" tests: the two write tests fail |
| `related.log` | conversation-writes, search-reads, snapshot-resume, task-writes, task-select, bot-link |
| `unit-attachments.log` | `cargo test attachments` (24 unit tests, moved with the module) |
| `clippy-default.log`, `clippy-all.log` | `clippy --all-targets -D warnings`, default and `--all-features` |

`run.sh <log> [name pattern] [files]` runs the suite; `run-base.sh` and `run-mutant.sh` point it at other binaries; `summarize.py <log>` groups divergences by route.

Still red on purpose (Rust has no such route): `POST /api/threads/:t/messages/:m/file` and `POST /api/bots/:id/tasks/:thread/forks`.
