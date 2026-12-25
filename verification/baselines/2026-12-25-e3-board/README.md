# E3: board, conversation sharing, rooms without a bot turn

> Later code for this item is in [2026-12-26-d3-e3-e4-code](../2026-12-26-d3-e3-e4-code/README.md): written, not compared with Node. Where the
> lists below call something not ported, that page is newer.

Pinned Node v0.1.213 (`7e949472`), a disposable fixture each, formats 2 and 3.

## What the pinned desktop Node does

The board (`/api/board*`, `board.json`) and conversation sharing
(`/api/bots/:id/tasks/:thread/share`, `/api/bots/:id/memory/team*`,
`conversation-shares.json`) exist only on a Team Cloud (`CLOUD_TEAM`). On a
desktop Node the board answers 404 `{"error":"no route: METHOD path"}` and a share
route answers 404 `{"error":"not found"}`; neither file is read or written.
Rust has no Team Cloud mode (`workspace_backup` refuses `OMB_CLOUD_ROLE=team`; the
registry answers a roster with Team Cloud facts with 501), so the real board, share,
limit and revoke behaviour cannot be compared and is not ported. See the gaps.

## Compared against Node

| Test | What it covers |
| --- | --- |
| `team-only.test.mjs` | board and share routes, every method, every caller kind (desktop owner, admin phone, chat-only phone, second admin, member, unknown token, frozen server) |
| `room-holds.test.mjs` | `POST /api/groups/:id/holds`: refusals in Node's order, stored hold, one `group` frame per change and none for no change, listing, restart, `kill -9` racing the write, each server opening the other's folder |
| `room-setup.test.mjs` | `PATCH /api/groups/:id/setup`: complete and skip, folder, note, responder, refusals, frames, restart, `kill -9`, cross-open |

## Gaps (not ported, reasons)

- Board logic, `board.json`, dispatcher, share create/read/limit/revoke, team memory,
  member-scoped visibility: Team Cloud only; needs an owner decision on whether Rust gets a Team Cloud mode.
- `/api/internal/board/*` for a chat-only session: Node 403, Rust 401 (harness-wide); the capability-token path needs a bot turn.
- A hold on a member that is working: 501, nothing written (it interrupts the turn, which belongs to the turn owner).
- Not served by Rust, still 404 empty: `POST /api/groups`, `/default`, `/cross-department`, `PUT /api/groups/order`,
  `PATCH` and `DELETE /api/groups/:id`, `POST /api/threads/:id/undo` (its real undo kinds need routine, webhook, skill and profile hosts).
- Rust answers a bare 404 for an unmounted path; Node answers `{"error":"no route: ..."}`. Global, not changed here.
- `workspace/wired/gate.rs` is private; `workspace/collab_gate.rs` is a copy that can go once it is widened.
