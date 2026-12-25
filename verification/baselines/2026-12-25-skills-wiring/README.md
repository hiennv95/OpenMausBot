# Skills library wiring on the default Rust server (2026-12-25)

Pinned Node is OpenMausBot 0.1.213 (7e949472). Every comparison starts a fixture workspace on each server and asks both
the same thing; formats 2 and 3 where the workspace layout matters.

## What is wired

| Slice | Behaviour | Compared in |
| --- | --- | --- |
| 1 | `WorkspaceSkills::bots` and `patch_assigned` read the roster and save `assignedSkills` through the workspace's locked bot writer, with the `bot` frame Node's `store.patchBot` sends | `wire-skills-library.test.mjs` "assignments" |
| 2 | `/api/skills-library[/{name}]`, `/api/bots/{id}/skills-library[/{name}]`, `/api/bots/{id}/skill-template` with Node's admin scope and Companion allowlist; the blanket 501 is gone | "routes" matrix (6 tests), `wire-skills.test.mjs` |
| 3 | Rename recovery, then `boot_sweep` (library on) or `rollback_sweep` (off) before the port is announced; skipped when the bots cannot be read; a failure is logged | "start-up" tests |
| 4 | `POST /api/bots/{id}/skills/{name}/share` and `POST /api/threads/{thread}/share-skill`; `SkillCards` answers `share_mode`, `share_bots`, `rename_bots`, `patch_assigned`, `source_audience`, `messages`; `skill_burger` read from config | "sharing a learned skill" (3 modes), route matrix |

Callers: owner, a paired phone, a second admin and a non-admin member. Write routes are in
`backend/rust/tests/fixtures/write-routes.txt`; the move freeze and backup refusals are compared in the assignment tests
(409) and the `write_routes` test.

## Results

| Run | Result |
| --- | --- |
| `wire-skills-library.test.mjs` | 14 pass, 0 fail (2 assignments, 6 route matrix, 2 start-up, 1 unreadable rename record, 3 sharing modes) |
| `wire-skills.test.mjs` | 12 pass |
| `wire-memory.test.mjs` | 10 pass |
| `desktop-readiness.test.mjs` | 11 pass (the allowlist of write routes gained the 7 new routes) |
| `move-freeze.test.mjs` | 24 pass |
| `agents-tools.test.mjs` | 20 pass |
| `cargo test --test write_routes` | 1 pass |
| clippy `--all-targets -D warnings`: default, `--all-features`, `--no-default-features` | clean |

Each differential was red first against the binary before the slice (slice 4: 9 failing of 14, the share routes were 404 or
501).

## Differences kept or masked

- bots.json is compared without `mainThreadKept` and `threadsIn`: Node writes them for every bot on its first save, Rust
  only for the bot it saves (the same exclusion the chat-merge and bot-arrive tests use).
- `managed-links.json` is not compared after a start: Node runs on a copy whose links point into Rust's folder.
- Clocks are masked: `importedAt`, `updatedAt`, `sharedAt`, ... and the per-bot "handed at" milliseconds in
  `skills-library/index.json`; archive folders are `<skill>.<uuid>/` and the uuid is masked.
- `section-contexts.json` is rewritten at a start by Node in a normalized key order; Rust writes the same order but keeps
  the values of members, coordination, defaults and colors as they are instead of re-normalizing them.

## Not ported (answer 501 and write nothing)

- `POST /api/bots/{id}/skills` with `{ source }` (GitHub import), `POST/DELETE .../skills/{name}/all-bots`.
- skill_manage create/update cards answered through the receipt, and every skill line for a workspace whose language is
  not English; the Share routes answer 501 in that case too.
- `skill_manage` against a Local VM or a non-workspace-files engine (`vm_workspace`, `vm_exec_allowed` keep their default,
  which is right while this server never starts a Local VM).
- `cardAnswerRefusal` is `None` past the gate: Rust has no loopback "service" trust, and the routes need admin scope.
- `SkillCards::messages` and `source_audience` for a room are exercised only through the Share routes' error paths; a
  receipt share needs a skill_manage create card, which is still a 501.

## Pre-existing, unrelated

`cargo test --lib companion::tests::shared_handshake_keys_are_bound_to_the_first_messages_point` fails on this branch; it
does not touch this code.
