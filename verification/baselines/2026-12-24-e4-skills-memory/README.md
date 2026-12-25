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
- Nothing of a bot's memory files, the Memory panel, the memory tools, the skill listing and switch routes, the skill
  tools or skill-burger.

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
| 2a | Skill precedence: own, then workspace and department, then imported, then built-in (engine native), then the project's | `host/skills-library.ts` `listBotSkills`, `skills.ts`, `workspace-skills.ts`, `imported-skills.ts`, `native-skills.ts` | `skills/bot.rs` and `skills/{own,workspace,imported,native}.rs` | `tests/bot_skills.rs` replays `bot-skills-node.json` (62 steps, `verification/bot-skills-oracle.mjs`); the data tree is compared after every write |
| 2b | Switching a skill on or off per bot, and removing it (own, workspace, department, imported, native, personal) | `routes/bot-skills.ts`, `native-skills.ts`, `imported-skills.ts` | `skills/bot.rs` router (`/api/skills`, `/api/bots/{id}/skills[/{name}]`) | same; 19 switches, each answer and tree compared as ordered text |
| 2c | Personal Claude skills, linked workspace folders, thread and nested project folders, the imported picker's 15-skill bound | `claude-user-skills.ts`, `workspace-skills.ts`, `imported-skills.ts` | same | same |
| 3a | `skills_list` and `GET /api/internal/skills`, with the `skillAuthoring` gate and room refusals | `index.ts`, `drivers/agents-call.ts` | `harness_mcp/routes.rs`, `agents_call.rs` | `tests/skills_list.rs` replays `skills-list-node.json` (`verification/skills-list-oracle.mjs`); lib test `skills_list_tests` |
| 3b | `skill_manage` create, update, patch, enable, disable, delete; receipts, switch cards, the person's answer, Undo, decision rows | `index.ts` stage glue, `skill-learn.ts`, `skill-patch.ts`, `skill-request-card.ts`, `host/skill-switch-host.ts`, `decision-log.ts` | `skills/{learned,staged,manage,decisions}.rs`, `harness_mcp/routes.rs`, `agents_call.rs` | `tests/skill_manage.rs` replays `skill-manage-node.json` (44 steps, `verification/skill-manage-oracle.mjs`); lib test `skill_manage_tests` (18 texts) |
| 4a | Skill Burger runs: each step kind, piped values, checks, decide rules and cases, pauses, failures, time limits, output cap, missing connections | `skill-burger/runner.ts`, `format.ts` | `skill_burger/{runner,format}.rs` | `tests/skill_burger.rs` replays `skill-burger-node.json` (55 steps through Node's own route handler, `verification/skill-burger-oracle.mjs`): answers, step rows, executor calls and run folder |
| 4b | Run state: a pause resumed once, by its bot, within a day (a week after a failed step); run history per burger | `skill-burger/run-state.ts`, `history.ts` | `skill_burger/state.rs` | same, with aged pauses and an aged history row |
| 4c | Finding a saved burger (skills library tagged `workflow`, or a bot's own), its revision, the run and resume routes and `run_workflow` | `skill-burger/store.ts`, `runs.ts`, `drivers/agents-workflow-tool.ts` | `skill_burger/{store,runs}.rs`, `harness_mcp/routes.rs`, `agents_call.rs` | same, plus lib test `run_workflow_tests` (56 texts) and `run_workflow_routes_run_and_resume_a_burger` over the harness router |
| 4d | Recovery after SIGKILL | `run-state.ts` (atomic files, take before run) | `skill_burger/state.rs` | `tests/skill_burger_kill.rs`: a child process paused and killed with SIGKILL resumes once in a new process; one killed inside a step is never replayed; saves cut off by SIGKILL leave only whole files |
| 5a | Skills library mode: the library listing, a bot's library skills by grant (assigned, every bot, department), opt-outs, the Chief's choices, install, update, retire, rename with its recovery record, usage, and the `/api/skills-library` routes | `skill-library.ts`, `department-skills.ts`, `skill-rename-recovery.ts`, `skill-usage.ts`, `routes/bot-skills.ts` | `skills/library.rs`, `skills/bot.rs` router (`/api/skills-library[/{name}]`, `/api/bots/{id}/skills-library[/{name}]`) | `tests/skills_library.rs` replays `skills-library-node.json` (89 steps, `verification/skills-library-oracle.mjs`): answers, files and bot assignments |
| 5b | The library switched on and off: each bot's copies migrated, deduplicated or skipped with why, assignments merged through `pending-assignments.json`, originals archived write-once, the rollback sweep and a bot's approved library skills put back | `skills-library-migration.ts` | `skills/migration.rs` | `tests/skills_library_migration.rs` replays `skills-library-migration-node.json` (29 steps, `verification/skills-library-migration-oracle.mjs`): reports, saved assignments and the data tree |
| 5c | Sharing a learned skill with the team: who gets it and who is skipped (a wider audience, a skill of their own), what an older conversation keeps and its one-time note, a teammate's rewrite, its Undo, the share's Undo, which shared skills a bot may edit | `skill-share.ts`, `bot-visibility.ts` `audienceWithin` | `skills/share.rs` | `tests/skill_share.rs` replays `skill-share-node.json` (42 steps, `verification/skill-share-oracle.mjs`) |
| 5c2 | The share glue around skill_manage: the receipt's Share button and the Skills page's Share route, `auto` mode sharing a skill as it applies, the shared skill listed editable with its revision in `skills_list`, a teammate's `update` and `rename` of it through skill_manage with their receipts and Undo, a batch refusing a shared skill's update | `host/skills-library.ts` (`harnessListing`, `harnessUpdate`, `harnessRename`, `afterOwnApply`, `shareFromReceipt`, `shareFromBot`, `undoReceipt`, `undoRename`), `routes/skill-share.ts`, the `index.ts` stage and undo glue | `skills/manage.rs`, `skills/share_routes.rs`, `harness_mcp/routes.rs` | `tests/skill_share_host.rs` replays `skill-share-host-node.json` (26 steps, `verification/skill-share-host-oracle.mjs`): answers, cards, assignments, decision rows and files |
| 5d | Adding a skill from a folder upload or a template | `skill-folder.ts`, `electron/skill-folder-plan.mjs`, `routes/bot-skills.ts` | `skills/folder.rs`, `skills/bot.rs` (`/api/bots/{id}/skill-template`, folder `add`) | `skills-library-node.json` folder and template steps |
| 5e | `skill_manage` `batch`: 2 to 20 writes applied one by one with receipts, or held on one card when the conversation does not apply writes on its own; the person's answer item by item, bound to the reviewed copy; a Stop that closes the card releases its items | `skill-batch.ts`, `host/skill-batch-host.ts`, `drivers/agents-skill-tools.ts` | `skills/manage.rs`, `harness_mcp/agents_call.rs` | `tests/skill_batch.rs` replays `skill-batch-node.json` (35 steps, `verification/skill-batch-oracle.mjs`): answers, cards, every batch card after each step, decision rows and files; lib test `skill_batch_tests` (20 tool texts and request bodies) |
| 5f | `workflow_edit` and its Undo | `skill-burger/edit.ts`, `drivers/agents-workflow-tool.ts` | `skill_burger/edit.rs`, `skill_burger/runs.rs`, `agents_call.rs` | `tests/skill_burger_edit.rs` replays `skill-burger-edit-node.json` (49 steps, `verification/skill-burger-edit-oracle.mjs`); lib test `workflow_edit_tests` (47 texts) |
| 5g | A run's file and page executors: a file written only inside the conversation's folder (links, device names, streams, escapes refused), a page opened through the bot's browser or cloud computer route | `skill-burger/executors.ts` `writeInside`, `browser` | `skill_burger/executors.rs` | `tests/skill_burger_executors.rs` replays `skill-burger-executors-node.json` (41 steps, `verification/skill-burger-executors-oracle.mjs`) on a real folder with links |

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
- **2, Gap.** Department skills given by a Team Cloud section and skills from a paired device need an account and the
  network. GitHub imports need the network.
- **3, Gap.** `skill_manage` `teammates` and `all_bots` act on the team library (Team Cloud: account and
  network); `import` fetches from the network; a `skills_list` search that offers skills from mounted MCP servers asks
  those servers over the network. Each answers 501 or says it is not ported.
- **4, Gap.** Script Skill Burgers run in psychoscript, a JavaScript interpreter that is not in `Cargo.lock`. Delegate
  steps hand work between bots, which the B3 session owns; without teammates a delegate step fails and its resume is
  refused, as pinned Node does. Computer steps need the person's computer or the cloud computer; without one the step
  goes to the bot, as Node does. App steps go through the connectors (an account).
- **5, Gap.** A run's shell step on the bot's own computer runs only in the bot box (`spawnCli` owner `bot`): the box
  is the open #9726, and running the command outside it would give the replay more than the bot's own call had, so
  `Executors::shell` refuses with `SHELL_NOT_PORTED`. A shell step `where: "vm"`, `vm.job` and the cloud computer's
  page step need the cloud computer (an account); the page step's route call is ported and tested with a fake route.
  App steps go through the connectors gate (an account); `Executors::app` refuses with `APP_NOT_PORTED`.
- **5, Gap.** GitHub and skills.sh imports into the library, and a batch item `import`, fetch from the network (501).
- **5, Gap (#9726).** What a turn sends to its engine is built on the Rust dispatch path, which stays off while #9726
  is open: the one-time note of new team skills (`shareNote`), the skills index trimmed for a conversation that started
  before a share (`conversationAssignedSkills`), and the post-turn skill review's shared skills (`reviewSkills`,
  `applyReviewUpdate`). `skills::share::prepare_share_note` and `conversation_assigned_skills` are ported and tested
  (5c); nothing calls them until that path does.
- **5, Gap (#9726).** A batch card's answer and a Stop that closes it reach the server through the conversation's card
  answer route, which in Rust is `workspace/claude_dispatch` (the Rust dispatch, off while #9726 is open). `resolve_batch`
  and `release_stopped_batch` are ported and tested (5e); the batch's turn continuation (`resumeRequest`,
  `answerCardNode`) lives on that same path.
- **5, Gap (owner's decision).** The migration and rollback sweeps run once at boot, after the rename recovery, from
  `main.rs` (`index.ts` lines 2837-2849), and the Share routes are mounted there too. The owner asked this session not
  to touch `main.rs` (the session pulling new code owns it), so `skills::migration::boot_sweep` / `rollback_sweep` and
  `skills::share_routes::router` are ported and tested (5b, 5c2) but have no caller yet.

## 4. Wiring notes

- `Harness::with_memory(Arc<dyn MemorySource>)` turns on `/api/internal/memory` and `/memory/log`; without it they answer 501.
- `MemoryRoutes::new(journal, bot_exists).with_task_titles(..).with_thread_notes(owns, scoped).router()` serves the
  Memory panel; mount it behind the app's own gate. Not mounted in `main.rs` here.
- `onShow` and `onThreadSaved` hooks of Node's memory routes are not wired.
- `BotSkills::new(data_dir, impl SkillsSource).router()` serves the skill listing and switches; `Harness::with_skills`
  turns on `skills_list` and, with `SkillToolSource::cards`, `skill_manage`; `Harness::with_burgers(impl BurgerSource)`
  turns on the Skill Burger run and resume routes. None is mounted in `main.rs` here, so a live server still answers
  them with 501. A client hanging up does not yet stop a run (`Stop` is never set by the route).
- The library routes ride on `BotSkills::router()` when `SkillsSource::skills_library()` is true; `skills::migration`
  `boot_sweep` / `rollback_sweep` and `skills::share` are library functions with no caller yet.
- `skill_burger::executors::Executors { bot_id, cwd, internal }` implements `StepExecutors`; `internal` is the turn's
  call to the server's own routes (`InternalRoutes`). `BurgerTurn::executors()` should return it once a turn is wired.
- Nothing here is mounted in `main.rs`: the session that pulls new code owns that file.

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
| `dc9cd04d9` | First version of this report |
| `07dab58df` | Skill listing, reading, switches and removal (item 2) |
| `fa2be2b2c` | `skills_list` (item 3a) |
| `8b6c943a0` | `skill_manage` (item 3b) |
| `aaa22245c` | Skill Burger runs, history, routes, `run_workflow`, SIGKILL recovery (item 4) |
| `d4aa598d5` | Items 2 to 4 in this report |
| `b006c3092` | Merge of `codex/rust-backend-replay-baseline` at `23d92f653` (E10, E1, E8) |

Every check below ran on the merge `b006c3092` (the commit after it adds only these lines to this file), on macOS arm64,
`CARGO_BUILD_JOBS=4`, one build at a time:

| Check | Result |
| ----- | ------ |
| `cargo fmt --check` | exit 0 |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| same with `--features data` | exit 0 |
| same with `--features contract-fixture` | exit 0 |
| same with `--all-features` | exit 0 |
| `./test-without-node.sh` | exit 0, 700 passed, 0 failed, 15 ignored |
| `./test-without-node.sh --features data` | exit 0, 735 passed, 0 failed, 15 ignored |
| `cargo build --locked --release --bins --examples` (before the Node comparisons) | exit 0 |
| `tests/differential/agents-tools.test.mjs` against pinned Node | 20 tests, 20 pass, 0 fail |
| `tests/differential/move-freeze.test.mjs` against pinned Node | 24 tests, 24 pass, 0 fail |

The same checks passed before the merge on `aaa22245c` (697 and 732 passed) and on `ebea7f5d6` for the memory slice.

`tests/memory_routes.rs`, `tests/memory_update.rs` and `tests/memory_search.rs` replay the Node recordings in this folder
and run inside `test-without-node.sh`. Mutants each test caught: `canRevert` always true, a changed refusal text, the
`updated` mark renamed, the `make_room` bound off by one, expired and superseded entries indexed, removed files kept in
the index.

`tests/bot_skills.rs`, `tests/skills_list.rs`, `tests/skill_manage.rs`, `tests/skill_burger.rs` and
`tests/skill_burger_kill.rs` run there too. More mutants caught: an imported skill ignoring the bot's off list, links not
synced, the picker bound, the git root, the name weight, size normalization, the model-invocable filter, the open-card
limit, the person-rule mark on a patch, kept references, a pause taken by another bot, the failed run's week, the timeout
wording. One mutant lived and is equivalent: a missing-case pause starting its step row again, which the row's own
de-duplication drops.

Recorded with `OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types
verification/<oracle>.mjs > <file>.json` for `memory-oracle`, `memory-update-oracle`, `memory-search-oracle`,
`bot-skills-oracle`, `skills-list-oracle`, `skill-manage-oracle` and `skill-burger-oracle`.

### Items 5a to 5g

| Commit | What |
| ------ | ---- |
| `a2e12c687` | Skills library routes, skills from a folder or a template, `workflow_edit` and its Undo (5a, 5d, 5f) |
| `d8f1994dc` | `skill_manage` `batch`, the file and page executors, the library migration and rollback sweeps, skill-share and its glue (5b, 5c, 5c2, 5e, 5g) |
| `da679ba4a` | Merge of `codex/rust-backend-replay-baseline` at `b2b9683d5`; `workspace/wired/skills.rs` (new on the base) reads a bot's `assignedSkills` and `createdAt` into `SkillBot` |

The base `codex/rust-backend-replay-baseline` was fetched before the run and had not moved (`619c9f3f2`, already in
`a2e12c687`). The checks below ran on `a2e12c687` with every 5b, 5c, 5c2, 5e and 5g change in the working tree: the
commit that adds this section holds exactly those files (a fingerprint of the diff and the new files was taken before
the run and matched after it), plus these lines. macOS arm64, `CARGO_BUILD_JOBS=4`, one build at a time:

| Check | Result |
| ----- | ------ |
| `cargo fmt --check` | exit 0 |
| `cargo build --locked --release --bins --examples` (before the Node comparisons) | exit 0 |
| `tests/differential/agents-tools.test.mjs` against pinned Node | 20 tests, 20 pass, 0 fail |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| same with `--features data` | exit 0 |
| same with `--features contract-fixture` | exit 0 |
| same with `--all-features` | exit 0 |
| `./test-without-node.sh` | exit 0, 743 passed, 0 failed, 15 ignored |
| `./test-without-node.sh --features data` | exit 0, 778 passed, 0 failed, 15 ignored |
| `tests/differential/move-freeze.test.mjs` against pinned Node | 24 tests, 24 pass, 0 fail |

`tests/skill_batch.rs`, `tests/skills_library_migration.rs` and `tests/skill_burger_executors.rs` were each checked
against a changed recording (an item status, a restore outcome) and failed as they should.

Recorded the same way with `skills-library-oracle`, `skill-burger-edit-oracle`, `skill-batch-oracle`,
`skill-burger-executors-oracle`, `skills-library-migration-oracle`, `skill-share-oracle` and `skill-share-host-oracle`.
`tests/skill_share_host.rs` was also checked against a changed recording and failed as it should.

### On the merge `da679ba4a`

The base had moved to `b2b9683d5`. The merge kept both new agents tools in `harness_mcp/agents_call.rs` (`attach_file` from
the base, `workflow_edit` from E4). Every check below ran on `da679ba4a` itself (the commit after it adds only these
lines), macOS arm64, `CARGO_BUILD_JOBS=4`, one build at a time:

| Check | Result |
| ----- | ------ |
| `cargo fmt --check` | exit 0 |
| `cargo build --locked --release --bins --examples` (before the Node comparisons) | exit 0 |
| `tests/differential/agents-tools.test.mjs` against pinned Node | 20 tests, 20 pass, 0 fail |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| same with `--features data` | exit 0 |
| same with `--features contract-fixture` | exit 0 |
| same with `--all-features` | exit 0 |
| `./test-without-node.sh` | exit 0, 819 passed, 0 failed, 15 ignored |
| `./test-without-node.sh --features data` | exit 0, 854 passed, 0 failed, 15 ignored |
| `tests/differential/move-freeze.test.mjs` against pinned Node | 24 tests, 24 pass, 0 fail |
