# E2 automation: what is ported, what is compared, what is still open

Branch `rust/team2-e2-automation`, from `codex/rust-backend-replay-baseline` at `a17297e39`.
Pinned Node: `7e949472` (`verification/upstream.lock`).

## Commits

| Commit | What |
| --- | --- |
| `25ad51859` | Sentinel in Rust and `tests/differential/sentinel.test.mjs` |
| `89d13e869` | `omb-backend sentinel …` routed in `main.rs` (route line only) |
| `e141228db` | Routine schedules, input checks, `routines.json`, ledger and owner records, `examples/routine_schedule.rs`, `tests/differential/routine-schedule.test.mjs` |
| `d6d86923e` | `/api/routines` router, the fixed answer taken out of `shell_reads.rs`, `tests/differential/routines-crud.test.mjs` |
| `29c08d058` | `/api/routines` routed in `workspace.rs` (route lines only) |
| `deeb0fd39` | Webhooks (`src/webhooks*`, `src/workspace/webhooks.rs`, `tests/differential/webhooks.test.mjs`), `GET /api/routines/wake`, clippy fixes, the new write routes in `tests/fixtures/write-routes.txt`, this report and the registry rows |
| `c446cb411` | `/api/webhooks` routed in `workspace.rs` (route lines only) |
| `55c36e238` | Merge of `codex/rust-backend-replay-baseline` at `7e0798b6d` (paired-phone pictures and files, skill folders from phones) |
| `afc29fb40` | Merge of `codex/rust-backend-replay-baseline` at `2485bd15e` (event stream as pinned Node writes it, Hermes account models at start) |

## Checks on the working tree before the commits

macOS arm64, `CARGO_BUILD_JOBS=4`:

| Check | Result |
| --- | --- |
| `cargo fmt --check` | pass |
| `cargo clippy --locked --all-targets -- -D warnings` with no feature, `--features data`, `--features contract-fixture`, `--all-features` | all exit 0 |
| `./test-without-node.sh` | exit 0, 837 passed, 0 failed |
| `./test-without-node.sh --features data` | exit 0, 872 passed, 0 failed |
| `cargo build --release --examples`, then `node verification/with-upstream.mjs node --test` on `sentinel`, `routine-schedule`, `routines-crud`, `webhooks`, `move-freeze`, and the shell-reads test of `conversation-writes` | see `final-*.log` |

`move-freeze` runs because the routine and webhook routes are new write routes: a frozen server refuses them as Node
does. The shell-reads test runs because `/api/routines` and `/api/webhooks` left the fixed answers. Red runs kept:
`sentinel-2.log` (one fingerprint mismatch, not reproduced since; the test now also checks the data dir did not change
between the two sides), `schedule-1.log` (cron, now refused on purpose), `crud-1.log` (Node writes
`owner-routines.json` at start; Rust when routines are first read).

## Ported

**Sentinel.** `omb-backend sentinel` is Node's `openmausbot sentinel`, off unless someone runs it. Compared with pinned
Node on the same data dir: first scan, unchanged rescan, rescan after new rows and after the end of a half-written log
line (each occurrence counted once), restart on the other side's files, a scan cut between its two writes (what
`kill -9` leaves, as each file is replaced whole), damaged state and issue lines, argument refusals and the default
`--out`. Unit tests use an injected clock.

**Routine schedules.** Once, daily and interval schedules are cleaned and their next, first and latest times worked out
as Node does, over about 250 cases in each of seven time zones around both daylight-saving changes, a leap day and a
year end.

**Routines: read, create, edit, switch on and off, delete, wake hold.** Compared answer by answer and file by file
(`routines.json`, the occurrence ledger and its mark, `owner-routines.json`): refusals, creations, edits including
switching on and off, a once routine whose time passed, a schedule change, a move to a missing bot, an event schedule,
deletions, `GET /wake` with and without a routine due within the hour, and the same after both sides start again on
the saved files.

**Webhooks: create, edit, switch, rotate the secret, read the address back, delete, and the receiver's checks.**
Compared answer by answer and with `webhooks.json`: zod's words for every refused field, creation with event types,
payload filters, pending verification and chat delivery, edits, a new secret, the address before and after it, and on
the loopback receiver the health check, unknown endpoints, wrong methods, wrong secrets (one rolling record per burst),
a captured verification event by bearer header and by GitHub signature, a paused webhook, a filter or event type that
does not match, bad JSON, a body over 256 KiB, a form body, a forged GitHub signature, deletion; after both start again
on Node's file and key, the same address comes back from the sealed secret, and a delivery id Node accepted before is a
duplicate on both.

## Gap

| Item | Why |
| --- | --- |
| Scheduler: timer, catch-up after restart, no double start, failure spacing, run limits, startup runs, `kill -9` during a run; waits and check-backs; a webhook delivery that clears every check, the webhook test button, posts to chat or a room; notifications from runs | Owner's decision (25/12/2026): everything that starts a bot turn waits for an entry point from the sessions on B3, A1 and A2; `workspace/history` and `claude_dispatch*` are not changed here. Rust keeps routines and checks deliveries; a due routine waits as if the computer were off, and a delivery that would run answers 501 and records nothing. |
| App triggers | They are created against the person's connected accounts on the connected-apps service (Composio): a real account and the outside network. `/api/app-triggers` keeps its fixed answer. |
| Cron schedules | Node computes them with `croner`, which has no counterpart in `Cargo.lock`; its parser's words are part of the answer. 501. |
| Limit-reset schedules | They need each engine's reset time and only matter to the scheduler. 501. |
| Room and cloud routines, attachments, a routine model, checks, scripts, event automations, several bots, read-and-draft, the daily brief, a chosen or lent computer, results conversations; webhook code routes, room webhooks, a chosen conversation | Each needs a part of Node not ported here. 501, nothing written; routines answer 501 on every route while `routines.json` holds such rows, runs, receipts, holds or notices, or the ledger holds occurrences; webhooks answer 501 while `webhooks-events.json` exists. |
| `OMB_WEBHOOK_SOCKET`, the bot API door on the webhook receiver | Not ported; the receiver listens on TCP loopback only. |
| Routines and webhooks for a paired phone or a signed-in member | Only the desktop owner is let in; Node's visibility and team rules are not ported. |
| `sentinel --check-install` | Rust installs no Sentinel schedule. |

Smaller deviations: a title cut inside a surrogate pair is written with U+FFFD (Sentinel) or refused with 501 (routine
and webhook names); a failed Sentinel scan names SQLite's error in Rust's words; Node writes `owner-routines.json` at
start, Rust when routines are first read; the webhook receiver needs `OMB_WEBHOOK_PORT` or `OMB_PORT` to know its port,
and prints its start line to stderr.

## Merge record

`55c36e238` merges `7e0798b6d` without conflicts. The merged code was checked again (macOS arm64, `CARGO_BUILD_JOBS=4`):

| Check | Result |
| --- | --- |
| `cargo fmt --check` | pass |
| clippy with no feature, `data`, `contract-fixture`, all features, `-D warnings` | all exit 0 |
| `./test-without-node.sh` | exit 0, 837 passed, 0 failed (`m-twn-default.log`) |
| `./test-without-node.sh --features data` | exit 0, 872 passed, 0 failed (`m-twn-data.log`) |
| `cargo build --release --examples`, release and contract-fixture release builds, then `sentinel`, `routine-schedule`, `routines-crud`, `webhooks`, `move-freeze` and the shell-reads test of `conversation-writes` against pinned Node | 4, 2, 3, 3, 24 and 1 pass, 0 fail (`m-*.log`) |

### Second merge

`afc29fb40` merges `2485bd15e` without conflicts; the routine and webhook route lines in `workspace.rs` stay as they
were. Checked again on the merged code (macOS arm64, `CARGO_BUILD_JOBS=4`):

| Check | Result |
| --- | --- |
| `cargo fmt --check` | pass |
| clippy with no feature, `data`, `contract-fixture`, all features, `-D warnings` | all exit 0 |
| `./test-without-node.sh` | exit 0, 838 passed, 0 failed (`n-twn-default.log`) |
| `./test-without-node.sh --features data` | exit 0, 873 passed, 0 failed (`n-twn-data.log`) |
| `cargo build --release --examples`, release and contract-fixture release builds, then against pinned Node: `sentinel`, `routine-schedule`, `routines-crud`, `webhooks`, `move-freeze`, the shell-reads test of `conversation-writes` | 4, 2, 3, 3, 24 and 1 pass, 0 fail (`n-*.log`) |
| `event-stream` and `snapshot-resume` from the merged part, with `OMB_RUST_SSE_BIN` set to the release build | 8 and 3 pass, 0 fail, none skipped (`n-event-stream.log`, `n-snapshot-resume.log`) |

The first run of `event-stream` and `snapshot-resume` left `OMB_RUST_SSE_BIN` unset: `event-stream` failed on that
check alone and `snapshot-resume` skipped two tests; the runs above set it.

The commit after the merges adds only these records and their logs.
