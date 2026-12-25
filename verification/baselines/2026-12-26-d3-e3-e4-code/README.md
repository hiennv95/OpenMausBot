# D3, E3 and E4: code written, not compared with Node

**Status: đã viết, chưa so với Node.** Pinned Node is v0.1.213 (`7e949472`). As the owner decided on 2026-12-25, no e2e run
and no Node comparison was made; the situations to compare are listed below for the last full pass before a release.
Nothing here closes a plan item.

**Đã biên dịch, chưa so với Node.** After the merge with `codex/rust-backend-replay-baseline` (2026-12-26, macOS arm64,
Rust 1.100.1): `cargo fmt` and `cargo check --all-features --all-targets` pass with no warning. Unit tests run with
`--all-features`: the library, the binary, and the integration tests for permissions, paths, stored data and secrets (memory,
skills, Skill Burgers, registry, workspace lease, settings, secret properties, `write_routes`, `outside_json`, `unsafe_sites`).
All pass. The tests named in `tests/needs-node.txt` were left out, and so were `skill_burger_kill` and `skill_share*`.

Fixed on the way: paired phones were refused at `/api/profile/learned` by the memory gate although `companion/src/routes.ts`
lets them through; opening a memory folder now reads its body with `json_input`; the freeze list names the home widget,
evidence and voice routes that the base had left out.

## What was written

| Item | Part | Where (`backend/rust/src`) |
| --- | --- | --- |
| D3 | A bot lists, renames, closes and files its conversations, and sets its main one | `workspace/history/coordinator_wake/threads.rs` |
| D3 | `start_thread` on a teammate, and `coordinate_bots` into a new or a named thread (5 a turn) | same, `handoff.rs` |
| D3 | `create_room`, `manage_room`, `post_to_room`, rooms in `room-targets` | `harness_mcp/room_*.rs`, `coordinator_wake/rooms.rs` |
| E3 | Make, order, change and delete rooms; default and cross-department rooms | `workspace/room_writes/records.rs`, `workspace/department_file.rs` |
| E3 | A room's conversations: open, change, mark read | `workspace/room_writes/threads.rs` |
| E4 | About me: learned list, remove, `memory_update` prefer and forget | `memory/learned.rs`, `workspace/wired/memory.rs` |
| E4 | Memory upkeep: status, tidy without model steps, open the folder | `memory/upkeep.rs` |
| E4 | A skill on all of the person's bots | `skills/all_bots.rs`, `workspace/wired/skills.rs` |
| E4 | `run_workflow` and `workflow_edit` live; list, read, rename, Undo, remove and recent runs of Skill Burgers | `workspace/wired/burgers.rs`, `skill_burger/store.rs` |
| E4 | Paired phones reach memory, skills, the Bot API settings, learned facts and Skill Burgers, as `companion/src/routes.ts` lists them | `companion/direct/origin.rs` |

Unit tests were written beside the code for names, paths, what is stored, who may call and what is refused.

## Situations for the last full pass

- **Rooms:** create, default, cross-department, order, change, delete; a guest, a member and a phone on each; frames in order.
- **A room's conversations:** open, change, mark read; a phone on each route.
- **Room tools:** `create_room`; every `manage_room` action; `post_to_room` with its limits, a ring of bots, a duplicate,
  the unanswered limit and two bots of one name; `room-targets` with rooms.
- **Thread tools:** list, rename, close, main, folders; `start_thread` on a teammate; `coordinate_bots` with a new and a named
  thread; the sixth thread of a turn.
- **Memory:** `memory_update` prefer and forget with About me; learned list and remove; upkeep status, tidy and open.
- **Skills on all bots:** put, remove, update, adopt, Undo, the card's answer (`wire-skills`, `wire-skills-library`, `wire-memory`).
- **Skill Burgers:** a run of file steps, one stopped halfway, one paused and resumed in a later turn, `kill -9` between steps;
  the rows and `runtime` frames of each step; edit and its Undo from the bot and from the app; rename, remove and put back;
  a session that did not save it; a phone on list, read and remove.
- **Walks:** `internal-authority`, `move-freeze` and `desktop-readiness` with the new routes; the phone route table.

## Gaps

### D3
- `models`, `engine-limits`, `shared-computers`, `create-bot`, `trigger-requests`, `options-card`, `voice-note`, `fill-login`,
  `vm-exec`, `computer/select`: still 501.
- `post-to-thread` and `retry-thread`: 501. A post without a wake is read by that thread's next turn, which is put together in
  `claude_dispatch*`; without that the words would be lost.
- `start_thread` on the bot itself, thread tools in a room, `coordinate_bots` with `answers`: 501 or 409.
- A Bot API call that passes every check still starts no turn (`automation.rs`).
- Hook, MCP and ACP contract tests beyond the gate; the MCP data difference is not explained with fixtures yet.
- A post made by a schedule counts toward the unanswered limit; `automationReports` is not updated by room posts.

### E3
- Team Cloud board and conversation sharing: an owner decision.
- Deleting a room's conversation, deleting a room that holds routines, a hold on a member that is working, a bot with narrowed
  visibility in a room, a new department while a Chief of Staff exists: 501, nothing written.
- Room changes on the default and by id take an admin only, narrower than Node.
- A format 2 folder can't open new room conversations.
- `POST /api/threads/{id}/undo` for routine, webhook, profile and team-memory cards.
- `bot.queued` is not sent when a thread is deleted; `group` frames may repeat where Node sends one.
- A thread opened by a hand-off gets no generated title; `closedBy` names the owner as "owner" on a hosted server.
- `workspace/collab_gate.rs` still repeats `workspace/wired/gate.rs`.

### E4
- **Skill Burger steps:** a command (#9726), an app action, a page, a cloud computer and a desktop action fail in words; only file,
  decide, judgement and hand-over steps go through.
- **Saving a run** as a Skill Burger, its draft and summary, a fix or a new case from a run: 501.
- A bot's turn doesn't list saved burgers when the skills library is off, and a turn resumed by teammates' replies doesn't get the
  line that sends it back into its run: both are put together in `engine/prompt*` and `claude_dispatch*`. `waiting_note` is ready.
- A burger kept as one bot's own skill still runs, but isn't moved to every chat at start.
- Step rows carry no `spoken` line, and are masked by shape only, not by the turn's own list of held secrets.
- A member session may change only burgers it saved, and may not put one back or read one for a bot: narrower than Node.
- **Team memory** (`/api/team-memory`, `propose_team_memory`): 501. This backend refuses a bot's turn while `team-memory.json`
  exists, because its prompt part isn't ported (`engine/prompt.rs`), so writing the file first would stop every bot.
- **Memory upkeep** makes no model call (capture, dream, contradictions, organize) and has no nightly timer; it says so.
- `memory_update` prefer from handed-on work or another person: 501; from a routine: 400. Forget is narrower than Node when the
  newest ask came from a hand-off or the Bot API. The runtime marks every turn's root as begun by a person, so this is decided from
  the messages.
- Learned facts for a session signed in with its own email, a `config.json` that Rust and Node read differently: 501.
- `all-bots` with `import`, and its Team Cloud scopes: 501.
- Teammate cards, GitHub and skills.sh import, MCP import, team notes in `session_search`, a Stop that closes an open batch card.

### Only on macOS
- Opening a memory folder with `/usr/bin/open`, and folders under `/Volumes`.
