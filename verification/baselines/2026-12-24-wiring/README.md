# Memory, Skills and Data wired into the running Rust backend, 24 December 2026

Branch `rust/wire-memory-skills-data`, from `rust/s01-a-clean-build` (`03d7b641e`). macOS arm64 only. Pinned Node is v0.1.213 (`7e949472`), run live beside the Rust binary on the same fixture, data formats 2 and 3. Nothing here was pushed.

| Slice | Commit | What a live server now does |
| --- | --- | --- |
| 1 Memory | `944ff02a` | Memory routes, the memory index kept with each message write, `session_search` over memory, `memory_log` tools |
| 2 Skills | `ca31a2da` | Skills page routes, `skills_list`, `skill_manage` with its cards, the person's answer on a skill card |
| 3 Data | the commit that holds this README | Data routes, export folders, idle closer, the bot's database ended with the bot, backup closes databases first, the shown card posted into the chat. **Only with `--features data`; the default build is unchanged.** |

## What each test proves

All files are in `backend/rust/tests/differential/`. Each compares a live pinned Node server with a live Rust server, with headers and bodies, and none sleeps (they wait on a listening server, a frame or a file).

- `wire-memory.test.mjs` (10): every kind of caller (owner, second admin, member, admin phone, chat-only phone, revoked phone, bot-link sign-in, companion with and without its token, foreign Origin, no sign-in) is answered as Node answers it on every memory route; writes leave the same files, and each server opens the folder the other wrote; `session_search` with scope memory finds what a write just indexed; kill -9 in a burst of writes leaves a whole file and journal; the backup holds the same memory files and journal; a frozen server refuses the writes; deleting the bot removes its memory.
- `wire-skills.test.mjs` (12): the same caller matrix on the Skills routes, with the routes Rust does not serve required to answer 501 "not ported" or Node's own refusal, never as served; writes (enable, disable, delete) leave the same `skill-state`, both servers open each other's folder, frozen, restarted, bot deleted; `skills_list` and `skill_manage` through the real agents proxy give the same text, cards and (after the person's `POST …/respond` with a wrong, right and repeated hash) the same bodies; kill -9 during a burst of switches; the backup holds the same skill state.
- `wire-data.test.mjs` (12, needs `OMB_RUST_BIN` built with `--features data`): the same caller matrix on the Data routes, where only `GET /data`, `POST /data/page` and a card's picture are open to a member or a paired phone; `data_show` and `data_export` in a turn give the same results, the same card posted into the chat, and the same file in the bot's folder; writes, freeze (including `POST /data/page`), restart, each server opening the other's folder, bot deletion ending the database; kill -9 during a burst of runs; the backup holds the same files.

## Results of the final runs

| Run | Binary | Result |
| --- | --- | --- |
| `wire-memory.test.mjs` | default | 10 pass, 0 fail |
| `wire-skills.test.mjs` | default | 12 pass, 0 fail |
| `wire-data.test.mjs` | `--features data` | 12 pass, 0 fail |
| `desktop-readiness.test.mjs` | default | 11 pass, 0 fail |
| `agents-tools.test.mjs` | default | 20 pass, 0 fail |
| `move-freeze.test.mjs` | default | 24 pass, 0 fail |
| `history.test.mjs` (session search and recall) | default | 22 pass, 0 fail |
| `cargo test --locked --all-features` through `with-upstream` | | 62 test binaries: 921 passed, 0 failed, 16 ignored (`cargo-test-all-features.log`, `--no-fail-fast`) |
| `cargo fmt --check`; `cargo clippy --locked --all-targets -D warnings` with no features, `--no-default-features`, `--features data`, `--all-features` | | all clean |
| `oxlint --deny-warnings` on the changed test files | | clean |

Logs: `memory-green-final.log`, `skills-green.log`, `data-green.log`, `desktop-readiness.log`, `agents-tools.log`, `move-freeze.log`, `history.log`. `memory-green.log` is the first complete memory run.

Not run: the full differential set, Linux, Windows, a real engine, the app's Memory, Skills and Data pages against this backend.

## Red, then green, and a planted defect for each slice

Red is the same test file against the binary built before any of this (`omb-backend-wire-base`): memory 5 of 5 fail (`memory-red.log`), skills 0 of 12 pass (`skills-red.log`), data 0 of 12 pass (`data-red.log`).

A planted defect was built, shown to fail, then reverted (the source was restored byte for byte):

- Memory: the route scope forced to a client's, so a chat-only phone reaches the memory routes (caught as "chat phone GET …/memory"); the index sync removed from the write, so `session_search` finds nothing of memory (caught).
- Skills: the routes' scope forced to a client's (caught as "chat phone GET …/skills", `skills-red`/matrix).
- Data: every Data route given a client's scope, so a chat-only phone reaches the admin-only `/data/` routes (caught as "chat phone GET …/data/", `data-planted-defect.log`).

## Fields masked in a comparison, and why

- Memory: `workspacePath`, with the data folder written `<dir>` (each server has its own folder); topic files' modification times after a restart (a copy takes new times); ids, `at`, `savedAt`, `change` and `revertOf` in the journal (random or clock values).
- Skills: `importedAt`, `updatedAt`, `at`, `createdAt`, `enabledAt`, `disabledAt` (clock); generated ids replaced by the order they first appear; `skill-state/<bot>/managed-links.json` after the first restart (it holds absolute links into the folder, and the fixture runs Node on a copy of Rust's folder).
- Data: `elapsedMs`, `createdAt`, `updatedAt`, `at`, `startedAt`, `finishedAt`, `durationMs` (clock); result-table names `r_<hex>`, `result_<hex>`, `data_<hex>` (random); inside a turn also the turn's folder, the bot id and the run time that the tool's text repeats; database files compared by name only (their bytes are DuckDB's own).

Nothing else was loosened. A route Rust does not serve is never compared as if it were served: it must answer with 501 or 503 and say it is not ported, or give Node's own refusal to a caller Node refuses.

## What changed outside the new files

- `workspace/wired/` (new): the gate (Node's `requiredScope` and the companion's list, then the same session checks the other mutating routes make), memory, skills, skill tools and cards, data.
- History files changed: **none** under `workspace/history*`. The memory index is kept in `workspace/wired/memory.rs` and `workspace/harness_history.rs`.
- `harness_mcp/routes.rs`: `MemorySource::unported`, `SkillToolSource::unported` (refuse whole with 501), and for Data `Harness::with_data_shown`, and `call_showing` in `data/tools.rs`.
- `workspace/claude_dispatch.rs`: a skill card's answer is settled before a turn's question is looked at.
- `workspace_backup/export.rs`: a bot folder's `.claude`, `.agents` or `.grok` skill link into its own `skills` folder is left out and counted in the warnings, as Node does. Without this a backup refused as soon as one skill was on. `workspace/backup_routes.rs`: with `data`, every database is closed before the copy, as Node's `releaseDataForBackup` does.
- `workspace/bot_lifecycle.rs`: with `data`, the bot's database is closed and removed before its folders are.
- `main.rs`, `workspace.rs`, `standalone_sessions.rs` (one function made visible), `desktop-readiness.test.mjs` (the new accepted write routes: `PUT /api/bots/{id}/memory`, `POST /api/bots/{id}/skills`, `PATCH` and `DELETE /api/bots/{id}/skills/{name}`), `bot-move-rest-harness.mjs` (`memory-journal`, `skill-state` and `bots` are copied when a server opens the other's folder).
- `tests/fixtures/write-routes.txt`: added `/api/bots/{id}/data/`, `/api/profile/learned` and `/api/profile/learned/{*rest}` (the first `cargo test` run failed `write_routes` until they were listed; `move-freeze` 24 of 24 and `desktop-readiness` 11 of 11 were re-run after).
- With the feature `companion-direct` off, the gate and everything on it are not built, so `--no-default-features` serves none of these routes and `memory_recall` refuses.

## Different from Node (not hidden)

Memory: upkeep and tidy, "open", learned facts and a room whose audience is restricted or whose main thread is ambiguous answer 501 whole; `canOpenHere` is false; Rust removes a deleted bot's memory journal with the bot, Node keeps it (the test asserts both).

Skills:
- Refused whole with 501: imports (GitHub, skills.sh, folder), the skills library and its feature switch, `all bots`, sharing, workspace skills, a bot on another computer, a bot with its own drive folder, rooms, a bot with tools switched off, a configured language other than English, a listing with a `threadId` when saved Skill Burgers exist, any person's answer on a card that is not a plain enable, disable or delete.
- Skill Burgers: `Harness::with_burgers` is **not** called. No step executor exists in Rust (the shell runs in Node's bot box, apps go through connectors, the browser through its route), so `run_workflow` stays refused with 501 rather than run a step that did nothing.
- A settled switch card answers `settlementPending` with Node's message, because Node resumes only a create or update card.
- A routes' path Node answers with its own "no route" JSON gets the same JSON.

Data (feature `data` only):
- `data_load` is refused (`engine_unavailable`, "needs the conversation's folders, which this backend was not given"): the per-conversation folder scope is not wired, so a person's file is never read or guessed at. `data_sql` over files outside the bot's database folder is refused the same way.
- Not wired: the live `{kind:"data"}` frame when a sheet changes, so an open Data page refreshes only when it asks again.
- Charts from a raw Vega-Lite spec and a card's picture answer `engine_unavailable` (503) and change nothing. Excel, SQLite and URL sources stay refused (the owner's decision).
- A backup holds the same files as Node's; Node's database is checkpointed and closed first, and so is Rust's.

## Proposed rows for `verification/deviation-registry.md`

| Item | Type | Pinning test | Note |
| --- | --- | --- | --- |
| Memory: upkeep, tidy, open, learned facts, restricted-audience rooms | Gap | `wire-memory.test.mjs` | 501 whole. |
| Memory: journal of a deleted bot | Deliberate | `wire-memory.test.mjs` (frozen and bot-delete) | Rust removes it with the bot; Node keeps it. |
| Skills: imports, library, all-bots, sharing, other-computer bots, rooms, non-English | Gap | `wire-skills.test.mjs` | 501 whole. |
| Skills: Skill Burger `run_workflow` | Gap | `wire-skills.test.mjs` | No step executor; refused. |
| Skills: person's answer on create, update, rename, import and batch cards | Gap | `wire-skills.test.mjs` | 501 whole. |
| Skills: backup leaves out managed task-folder skill links | Gap | none | Only a bot folder's links are left out; one under `task-workspaces/` still stops a backup. |
| Data: `data_load` and files outside the bot's folder | Gap | `wire-data.test.mjs` | No conversation-folder scope. |
| Data: the live `data` frame | Gap | none | Not sent. |

## Not done

- A bot's `data_load` scope, the live `data` frame, Skill Burger steps, skill imports and the skills library, task-folder skill links in a backup.
- The Memory, Skills and Data pages of the app were not driven against this backend.
