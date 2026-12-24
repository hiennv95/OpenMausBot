# E4: skills and memory

Pinned Node is upstream `7e949472` (`verification/upstream.lock`); `server/...` paths are in that tree. Rust is branch
`rust/team2-e4-skills`, cut from `codex/rust-backend-replay-baseline` at `8039e990d`. Every recording below was made on a
fresh temporary data folder; no app data and no real account was used.

## 1. What Rust already had

- `engine/prompt.rs` and `engine/prompt/workspace.rs`: the bot's own skills in the turn's skills index (`own_skills`,
  manifest `skill-state/<bot>/skills.json`).
- `workspace/claude_dispatch/native_skills.rs`: the per-bot native and imported skill switches as Claude deny rules
  (baseline `2026-12-20-native-skill-switches`).
- `workspace/claude_dispatch/user_skills.rs`: personal Claude skill folders (baseline `2026-12-20-personal-skills`).
- `harness_mcp/agents*.rs`: the agents server, its gate and the ported tools (baseline `2026-12-22-agents-tools`).
- `harness_mcp/session.rs`: `session_search` over conversations; memory and team scopes refused with 501.
- Nothing of a bot's memory files, the Memory panel, the memory tools or skill-burger.

## 2. List of work against pinned Node, and where each item stands

| # | Item | Node | Rust | Test against pinned Node |
| - | ---- | ---- | ---- | ------------------------ |
| 1a | Read a bot's memory: overview, capacity, file, thread notes | `memory-store.ts`, `routes/bot-memory.ts` | `memory/store.rs`, `memory/routes.rs` | `tests/memory_routes.rs` replays `memory-node.json` (61 steps, `verification/memory-oracle.mjs`) |
| 1b | Write and delete memory files, conflicts, size cap, secret masking | same | same | same |
| 1c | Journal of changes and Undo (revert), refusals | `memory-journal.ts` | `memory/journal.rs` | same, journal files compared byte for byte |
| 1d | One bot never reads or undoes another bot's memory | `routes/bot-memory.ts` | `memory/routes.rs` | same, plus `one_bot_never_reads_or_undoes_another_bots_memory` |
| 1e | `memory_log` tool and `POST /api/internal/memory/log` | `routes/internal-memory.ts` | `harness_mcp/routes.rs`, `agents_call.rs` | `memory-node.json` LOG steps |
| 1f | `memory_update` tool: append, replace, remove, supersede, forget, until, archive, thread notes, scope | `workspace.ts`, `thread-notes.ts`, `routes/internal-memory.ts` | `memory/update.rs`, `harness_mcp/routes.rs` | `tests/memory_update.rs` replays `memory-update-node.json` (39 steps, `verification/memory-update-oracle.mjs`), `profile-learned.json` compared exactly |
| 1g | Memory search: the `memory_files` / `memory_fts` index, `session_search` scope `memory` | `workspace.ts` `syncMemoryIndex`, `message-db.ts` `recallMemory` | `memory/search.rs`, `harness_mcp/session.rs` | `tests/memory_search.rs` replays `memory-search-node.json` (22 searches, `verification/memory-search-oracle.mjs`); `agents-tools.test.mjs` compares scope `memory` and `team` for a bot whose memory is off |
| 2 | Skill precedence and switches (built-in, personal, workspace, department, imported) | `host/skills-library.ts` `listBotSkills`, `skills.ts`, `imported-skills.ts`, `workspace-skills.ts`, `native-skills.ts`, `routes/bot-skills.ts` | not ported | Gap |
| 3 | `skills_list` and `skill_manage` tools and who may call them (`skillAuthoring`) | `/api/internal/skills` routes in `index.ts`, `agents-call.ts` | not ported (501) | Gap |
| 4 | Skill-burger: multi-step skills, run history, recovery after an interruption and kill -9 | `skill-burger/*.ts` | not ported | Gap |

## 3. Gaps

- **1g wiring.** `WorkspaceHistory` does not implement `HistorySource::memory_recall` yet, so a live workspace still answers
  scope `memory` for a bot whose memory is on with 501. The index is written inside the `messages.db` writer's
  transaction, which belongs to the workspace and its lease (`workspace/history.rs` `MessageWriter::write`); hooking it up
  touches the workspace that the B3 session owns. `memory/search.rs` takes a `&Connection` so the hook-up is one call.
  Scope `all` and `team` for a bot whose memory is on stay 501: team notes are Team Cloud. The `session_search` text
  for memory hits is ported from `drivers/agents-call.ts` and `memory-search-text.ts` but no live answer reaches it
  until that hook-up; team hits are never rendered.
- **1, not ported.** `memory_update` `prefer` and `forget` from About me (501), outside proposals, cloud lending review and
  the Team Cloud member layer (account and network), Upkeep and Tidy (an LLM call), opening the folder (the desktop).
  The Memory panel's `reviewed`, `mine`, `upkeep`, `tidy`, `open` and `profile/learned` routes are not served.
- **2, 3, 4.** Not started: this goal stops at its 60-turn limit. Item 2 is about 4,100 lines of Node across six
  modules with the library, sections and device listings; item 4 is about 3,000 lines (without tests) whose runner drives engine turns,
  delegation, browser and computer steps. Each needs its own oracle; none needs a new crate, an account or the network,
  except department skills from Team Cloud sections and skills from a paired device.

## 4. Wiring notes

- `Harness::with_memory(Arc<dyn MemorySource>)` turns on `/api/internal/memory` and `/memory/log`; without it they answer 501.
- `MemoryRoutes::new(journal, bot_exists).with_task_titles(..).with_thread_notes(owns, scoped).router()` serves the
  Memory panel; mount it behind the app's own gate. Not mounted in `main.rs` here.
- `onShow` and `onThreadSaved` hooks of Node's memory routes are not wired.

## 5. Commits and results

Commits on `rust/team2-e4-skills`, oldest first:

| Commit | What |
| ------ | ---- |
| `96f86cf6f` | Memory files, journal, Undo, the Memory panel router, `memory_log` |
| `2b3234106` | `memory_update` |
| `d0e099f9f` | Memory search, `session_search` scope `memory` |
| `718e94c5b` | Index dates forget the oldest bot first |
| `69bfc0107` | Merge of `codex/rust-backend-replay-baseline` at `06fe767d7` (E10) |
| `a0b533e39` | Memory panel writes named in the freeze list (`tests/fixtures/write-routes.txt`) |
| `ebea7f5d6` | Memory hits and the memory-off team answer in the `session_search` text |

Every check below ran on `ebea7f5d6` (the commit after it adds only this file), on macOS arm64, `CARGO_BUILD_JOBS=4`:

| Check | Result |
| ----- | ------ |
| `cargo fmt --check` | exit 0 |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| same with `--features data` | exit 0 |
| same with `--features contract-fixture` | exit 0 |
| same with `--all-features` | exit 0 |
| `./test-without-node.sh` | exit 0, 686 passed, 0 failed |
| `./test-without-node.sh --features data` | exit 0, 721 passed, 0 failed |
| `cargo build --locked --release --bins --examples` | exit 0 |
| `tests/differential/agents-tools.test.mjs` against pinned Node | 20 tests, 20 pass, 0 fail |
| `tests/differential/move-freeze.test.mjs` against pinned Node | 24 tests, 24 pass, 0 fail |

`tests/memory_routes.rs`, `tests/memory_update.rs` and `tests/memory_search.rs` replay the Node recordings in this folder
and run inside `test-without-node.sh`. Mutants each test caught: `canRevert` always true, a changed refusal text, the
`updated` mark renamed, the `make_room` bound off by one, expired and superseded entries indexed, removed files kept in
the index.

Recorded with `OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types
verification/<oracle>.mjs > <file>.json` for `memory-oracle`, `memory-update-oracle` and `memory-search-oracle`.
