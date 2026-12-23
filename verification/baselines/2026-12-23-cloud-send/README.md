# `move` (Node's cloud-send): inventory before any code

Source: pinned Node v0.1.213 (7e949472), `server/routes/cloud-send.ts` and the modules it names. Scope here is a
desktop-managed server with one owner (`cloudHome` false, `deps.refusal` unset). Today Rust has none of it (nothing in this file has been run yet): no
`/api/cloud-send/*`, no `/api/move/freeze`, and it does not advertise `move`.

Every `/api/cloud-send/*` route is admin scope (request-auth's default). The route table's outer gate runs in this
order: team `refusal` (not on a one-owner server), then the `?scope=` token (409 when unknown), then the sub-routes. On
a one-owner desktop server `home` is false, so everything that answers only a Cloud home is not reachable.

## Routes, callers, effects (one-owner desktop server)

| Route | Method | Reads | Writes | Notes / limits |
|---|---|---|---|---|
| `/api/cloud-send` (`?item=`, `?move=1`, `?bot=`, `?scope=`) | GET | bots, skills (name, sha256, enabled), pictures, logins (vault), 1Password grants, vault secrets, profile and language, move kinds (automations, calls, skill extras, bot fields) | nothing | per-part 24-hex hashes of canonical JSON; `cache-control: no-store`; `made` for a bot a copy made |
| `/api/cloud-send/changes?bots=` | GET | bots, engine instances, MCP servers, each skill's SKILL.md text | nothing | at most 500 ids; 404 when none valid |
| `/api/cloud-send/manifest` (`?attachments=0`, `?files=0`) | GET | everything above plus memory files and journal, learned/forgotten, team memory, rooms, connections, conversation heads, attachment names, bot files | nothing | `vault: 1`; 404 without chats deps |
| `/api/cloud-send/chats` (`?attachments=1`) | GET | newest row per conversation, settings per conversation, rooms, attachment sizes | nothing | scoped by `bot`/`scope` |
| `/api/cloud-send/chats/ids` | GET | row ids of one conversation from a point | nothing | 404 unknown conversation |
| `/api/cloud-send/chats/rows` | GET | rows after a number/id, paged | nothing | 300 rows, 2 MiB per page past the first; a row always whole |
| `/api/cloud-send/chats/attachment/:name` | GET | one stored attachment | nothing | streamed, up to FILE_MAX_BYTES; name pattern checked |
| `/api/cloud-send/chats/verify` | POST | row ids and parent links | nothing | 2 MiB body, 5000 ids a conversation |
| `/api/cloud-send/chats/attachments` | POST | which of up to 2000 names exist | nothing | 256 KiB body |
| `/api/cloud-send/files` (`?path=...`) | GET | list of the bots' files; or one part of one file by offset | removes stale `.partial` files when listing | uses the move file rules (`bot_move_files.rs` has the selection) |
| `/api/cloud-send/kind` (`?key=`) | GET | one automation, skill extra or bot record | nothing | 404 not here |
| `/api/cloud-send/memory` (`?bot=`) | GET | learned state and team memory, or a bot's memory files and journal | nothing | needs the memory store |
| `/api/cloud-send/copied` | GET/POST | bots brought by a copy (`cloud-send-lineage`, `cloud-copy-made`) | POST writes | owner |
| `/api/cloud-send/scope` | POST | bot list | an in-memory token | 8 MiB body |
| `/api/cloud-send/home` family (`homeRoute`) | GET/POST | bots returned home | bots, webhooks | computer side after bots came home |
| `/api/move/freeze` | GET/POST/DELETE | freeze state, busy bots | freeze file/state; refuses writes with 409 `moved`; companion phones get 410 | loopback only |

Writes that need a Cloud owner (`owner(auth)`): `POST /chats`, `POST /chats/settings`, `POST /chats/owner`,
`POST /chats/attachment/:name`, `PUT/DELETE /kind`, `POST /memory`, `POST /files`.

## Hosted-Cloud only (out of scope here, unreachable on a one-owner desktop server)
`/lease` (one computer at a time moves in), `/arrived`, `/automations-off` (cloudHome), `/verify-secrets`
(home with connection fingerprints), team `refusal` and `scope(auth)` for a move into a team, owner stamping of lines
(`owner.here` false), `HOSTED_*` limits.

## What Rust has and lacks
- Has: conversation store and history export (`workspace/history`), attachments (`workspace/attachments.rs`) with
  contained, streamed reads, the move file selection (`bot_move_files.rs`), backup reader, rooms (groups), bot registry,
  provider settings and `config.json` reader.
- What Rust code touches of memory, skills and credentials (read in full where it matters):
  - `engine/prompt/memory.rs` (+ `engine/prompt.rs`): reads a bot's `MEMORY.md` and `memory/*.md` to build a turn's
    prompt: expired lines dropped, cut at 200 lines / 24000 bytes, a topic index. Display-shaped and lossy, so it cannot
    give the memory files, hashes, lines or journal a manifest needs.
  - `engine/claude_invocation.rs`: passes `user_skills_dir` and `disabled_native_skills` to the Claude CLI. It lists no
    skills and reads no SKILL.md.
  - `workspace/task_writes/template_files.rs` and `botmrr/*`: install and export bot packages. They write
    `workspaces/<bot>/skills/<name>/SKILL.md` and a `skills.json` manifest under the state folder, and write the
    routines file. So the on-disk shape of a skill is known and a reader for it is feasible, but nothing lists a bot's
    skills with name, sha256 and enabled the way Node's `listBotSkills` does (library and org skills, symlinks, the
    disabled list are not covered).
  - `workspace_backup/*`: exports a workspace and refuses webhook credentials (`secretHash`, `sealedSecret`); it says in
    words that saved credentials and connections are not transferred. It is a file reader and a refusal list, a model
    for "no secret-class file is served", not a vault reader.
  - `workspace/history/move_mcp.rs` (mine): Node's `parseStoredMcpServer` rules, reusable by `/changes`.
- Still missing with no Rust reader: logins/vault/secrets, 1Password grants, learned/forgotten and team memory, memory
  journal, connections, calls, `canonicalJson`/`partHash`, routines and webhooks as runnable things, the engine
  `addressHere`/`runsHere` rules, the personal-secrets list (`PERSONAL_SECRETS`), `canUseMcpServer` tool scopes.

## Corrections after reading the rest of the source
- Manifest also carries `automations` (key and on/off of each routine, call, webhook, app event), `runs` (finished
  routine runs), `rooms`, `learned`, `forgotten`, `teams`, `connections`, `journal`, memory files with line identities,
  attachment names and bot files. A manifest is therefore far more than the comparison: it needs the automation stores
  too. Not servable until each of them is.
- `/changes` needs: MCP parsing (have), tool scope, `runsHere`/`addressHere` and Ollama/LM Studio detection (missing),
  `PERSONAL_SECRETS` (missing), skill texts of enabled skills (reader feasible, see above), and teammates (bot tasks'
  `openedBy`, `@mentions` in the soul, chiefs and their departments: all in the roster, so feasible).
- `/copied` GET is a read: `{ v: 1, bots: copiedBots(dataDir) }`, reachable by any admin caller; POST needs the owner.
- `/home` (`POST`) is reachable on a one-owner desktop server (the outer branch is `!deps.cloudHome`) and writes: it
  deletes the moved-from record and appends a notice line to each affected bot. A write slice.
- `/lease` and `/arrived` need `home`, which is `cloudHome` or `ownHome(auth)`. `ownHome(auth)` is true for a session
  of a server with one person's own, so these may be reachable by the owner's session on a one-owner server; I have not
  measured it. Treat them as write slices to check, not as out of scope. `/automations-off` needs `cloudHome`: out of
  scope.
- `/scope` (POST) only stores a bot list in memory and returns a token; any admin caller.

## Slices (reads before writes; nothing half-served is reachable)
0. Gate: a route table for `/api/cloud-send/*` and `/api/move/freeze` that refuses every caller exactly as Node does
   (chat-only phone, revoked phone, companion, browser page, bot-link sign-in, a server with a second person) and
   answers 501 in words for an allowed caller on a route not yet served. Compared with Node over a caller matrix.
1. Chats by row: `GET /chats`, `/chats/ids`, `/chats/rows`, `/chats/attachment/:name`, `POST /chats/verify`,
   `POST /chats/attachments`. Depends only on things Rust has. Bounded reads, no workspace lock while streaming.
2. Bot files: `GET /files` list and part reads.
3. Changes: `GET /changes` (served when no bot has a skill; refuses in words otherwise).
4. Comparison and manifest: served only when logins, secrets, 1Password, skills, memory, journal and connections are
   all absent; otherwise 501 in words. Needs `canonicalJson` and `partHash` ported with a corpus check against Node.
5. Kind and memory reads (blocked on the automation and memory stores; refuse in words).
Write slices (not started): chats/attachment writes, kind PUT/DELETE, memory POST, files POST, scope, copied, home,
freeze. They need the owner (Cloud) side or stores Rust lacks and are the last to reach.
