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

## Measured on pinned Node: who may call (slices 0 and 1)

Measured by `backend/rust/tests/differential/cloud-send-gate.test.mjs` on pinned Node and Rust side by side, in formats 2
and 3, on a one-owner server, a server with two admins and a server with a member. The first sweep (every route in the
inventory, bodies empty or invalid so nothing changes) is what the table below records.

| Caller | Every `/api/cloud-send/*` and `/api/move/freeze` route |
|---|---|
| Desktop owner (owner header, with or without the app's origin) | allowed; GETs answer, writes reach their own checks |
| Companion header with the owner token | same as the desktop owner |
| Companion header alone | GETs answer as for the owner; writes 403 "this change must come from the desktop app or a paired phone" |
| Browser page, no token | 401 "this browser is not signed in" |
| Browser page with the owner token | reads allowed; the six owner-only writes (`chats/settings`, `chats/owner`, `files`, `kind`, `memory`, `copied`) 403 "Only My Cloud's owner can …" |
| Admin phone, one owner | allowed, except `/changes` 404 `not found`, and `/api/move/freeze` 403 "Only OpenMausBot on this computer can do this." |
| Admin phone, a second admin or a member on the server | reads allowed; the six owner-only writes 403 "Only My Cloud's owner can …" |
| Chat-only phone (no admin scope) | 403 "this session lacks the admin scope" on every route |
| Revoked phone | 401 "this session has expired or was revoked" on every route |
| Bot-link sign-in | 403 "This sign-in is only for the link between a computer and its Cloud." on every route |
| No sign-in at all, over loopback | GETs answer as for the owner; writes 403 "this change must come from the desktop app or a paired phone" |

Node answers an unknown `?scope=` with 409 "This move's bots are no longer known here." before any route, for every
allowed caller. Rust serves no scope, so every `scope` is unknown.

**`/lease`, `/arrived`, `/verify-secrets`:** on a one-owner desktop server they answer an allowed *desktop* caller 404
(`no route: POST /api/cloud-send/lease`, `no route: POST …/arrived`, `{"error":"not found"}` for `verify-secrets`), and an
admin *phone* 400 (its body is checked; the route exists because the phone is the server's owner). On a server with a
second admin or a member they answer 404 to everyone. `/automations-off` answers 404 `no route` to everyone on a desktop
server (it exists only on a Cloud).

Two things in that table the reader should weigh: reads by "no sign-in" over loopback and by the bare companion header
are Node's own behaviour (`authorize_read` in Rust does the same), and a bot-link sign-in is refused before any route by
a guard that is not part of this slice, so its refusal lacks the `cache-control: no-store` and
`x-content-type-options: nosniff` headers that every other answer carries (the test pins that difference).

### The Rust gate

`src/workspace/history/cloud_send.rs` answers as measured: a refusal is Node's refusal, word for word. For an allowed
caller, a route Rust does not serve answers **501** with "This part of a move to My Cloud is not available on this server
yet." and reads and writes nothing. A real companion-direct request is answered 404 `no route`, as the companion's
allow-list gives it. `move`, `botMove` and `botLink` are still not advertised.

### Served now: chats by row (slice 1)

`GET /chats` (`?bot=`, `?attachments=1`), `GET /chats/ids`, `GET /chats/rows`, `GET /chats/attachment/:name`,
`POST /chats/verify`, `POST /chats/attachments`. Compared whole (status, `content-type`, `cache-control`,
`x-content-type-options`, body) against Node for every caller above, in both formats.
`backend/rust/tests/differential/cloud-send-chats.test.mjs` covers 650 rows in a conversation (pages of 300), a first row
of 2.5 MB and rows of 1.8 MB (a row bigger than a page goes alone), a row whose parent is stored after the page's end (a
page shrinks to the rows before it, or reads through it), rows added between two pages, a row removed and its number
given out again, a deleted conversation, side threads, a room and a room's thread, a quiet room and a direct room.

Rows this big are added after the servers start: Rust's start refuses a workspace that already holds a row over its
256 KiB budget ("transcript page exceeds fixture budget"). That is the existing start-up check, not this route.

### Containment (what the tests prove)

* An attachment is served only when it is a regular file directly in `<data dir>/attachments/` whose real parent is that
  folder, opened without following a link and unchanged since it was inspected. A symlink to a file outside the workspace,
  a folder with a file's name, a name with `..`, `%2F`, spaces, a leading dot, `.partial`, a long name or extension, and
  `config.json` (which is in the data folder, not the attachments folder) are all 404. A sentinel string kept outside the
  workspace never appears in any answer.
* A symlinked `attachments` folder is followed, as in Node; a symlink inside it is not.
* `/chats` lists conversations, never files; `?attachments=1` lists only files that are regular and named by a row.
* A second admin, a member, a chat-only phone, a revoked phone, a browser page and a bot-link sign-in each get exactly what
  Node gives them (a refusal or, for the second admin and the member, the same reads).

### Differences left

* The data folder is written as its real path (`/private/var/…` on macOS where Node writes `/var/…`) in `dataDir`; the
  tests compare after replacing either spelling with `<dir>`. Row paths are matched against the same spelling.
* A session carrying an e-mail address is not told apart from one without (own-home's e-mail check is not ported).
* Rows kept only in old `messages-<thread>.json` files are refused with 503; Node reads them.
* A room name or bulletin that Node would cut inside a surrogate pair is refused with 503 instead of cut.
* Windows case folding of attachment names is not done.
* The 64 MiB read cap when a page must reach past its first rows: a longer page answers 503 "Could not read this
  computer's chats."; Node has no cap.

### Evidence for slices 0 and 1

* `red-cloud-send.log`: the gate and chats tests against the binary before this change: 21 tests, 0 pass, 21 fail.
* `green-cloud-send.log`: the same tests and `desktop-readiness.test.mjs` after: 32 tests, 32 pass, 0 fail, 0 skipped.
* `defect-attachment-containment.log`: attachments served by following links (no `lstat`, no real-folder check, no
  `O_NOFOLLOW`): 4 of the 15 chats tests fail (both formats, the attachments test and the symlinked-folder test).
* `defect-verify-stamps.log`: `verify` never counting unstamped lines: 2 fail (both formats, "a check of ids and paths").
* `green-neighbours.log`, `red-baseline-neighbours.log`: bot-move-rest, bot-move-size, bot-link-pair,
  desktop-readiness, conversation-writes and mobile-standalone-baseline. Their failures (`paired`; the typed-code
  standalone session; "a phone follows send…"; "the phone receives Node's Stop label…") fail the same way on the binary
  from before this change.
* `desktop-readiness`'s list of write routes that a default backend answers (not 404/405) gains `POST` and `DELETE`
  `/api/move/freeze`, which now answer 501 to the desktop.

## Served now: bot files, list and parts (slice 2)

`GET /api/cloud-send/files` (a listing of path, size and sha256, and the free and total bytes of the data folder's disk)
and `GET /api/cloud-send/files?path=&offset=&length=` (up to 8 MiB of one file), for every caller that may read, compared
whole with pinned Node by `backend/rust/tests/differential/cloud-send-files.test.mjs` in formats 2 and 3.

* The listing walks `workspaces/<bot>` and `task-workspaces/<bot>` of each bot in the roster (`?bot=` narrows it), in
  UTF-16 name order, with the same rules as the size estimate (`movedFilePath`, `walksInto`: memory, skills, `.claude`,
  `.agents`, `.grok`, `node_modules`, names that are not portable, and everything a workspace backup leaves out are not
  listed). A file is listed from its `lstat`: a link to a file, and a link to a folder, are never listed or entered.
* A part is read only when every part of its path, from the data folder down, is not a link, and the file is a regular
  file. A path that is not a bot file (`config.json`, `logins-key`, `registry.db`, anything with `..`, an empty part, a
  leading `/`, `:` or a backslash) is 404 `no such bot file`, as is a query that fails Node's schema (an offset or length
  that is not a whole number in range, an offset past 2^53-1, a length of 0 or over 8 MiB). An offset past the end is 200
  with no bytes, and a file that shrank returns what is left.
* Stale partial files are removed as Node removes them: files ending `.partial` in `tmp/move-files/` last written more
  than a day ago, by the listing only, and a link named `.partial` is removed itself while its target stays.

### Differences left in slice 2 (each pinned by a test)

* A bot folder that is a link (`workspaces/<bot>` pointing elsewhere) is listed by Node through the link, which hands out
  the hashes and sizes of files outside the data folder. This server lists nothing below such a link. Parts below it are
  404 on both.
* When `tmp` or `tmp/move-files` is a link, Node removes stale partial files through it; this server removes none.
* A part request for a folder is 500 with the operating system's message on Node; here it is 404 `no such bot file`.
* A listing that fails part way (an unreadable folder) answers 503 here; what Node answers was not measured.
* The free space is read from the disk twice a moment apart; the test checks the total is equal and the free bytes are
  within 256 MiB of each other.
* Not tested: the 200,000-file cap, files near FILE size limits, and a file replaced by a link between the listing's
  `lstat` and its hashing (here the open refuses a link; Node would read through it).

### Evidence for slice 2

* `red-files.log`: the files tests against the binary before this slice: 8 tests, 0 pass, 8 fail.
* `green-slice2.log`: gate, chats, files and desktop-readiness after: 40 tests, 40 pass, 0 fail, 0 skipped.
* `defect-files-follow-links.log`: a part read through links: 2 of 8 fail (both formats, "one part of one file").
* `green-neighbours-slice2.log`: bot-move-rest, bot-move-size, bot-link-pair, conversation-writes and
  mobile-standalone-baseline: 256 tests, 247 pass, 4 fail (`paired`, the typed-code standalone session, "a phone follows
  send…", "the phone receives Node's Stop label…": the same four that fail before this work), 3 skipped (bot creation on
  formats 2 and 3, and a 12 MiB peak-memory log line, which their files skip on their own).
## `GET /api/cloud-send/changes` stays 501 (slice 3)

A Cloud home gets 404 `not found` as on Node. Everywhere else it answers 501. It is not served because the answer needs
more than a few small rules, and each is a piece of Node this server does not have:

* `PERSONAL_SECRETS` (`electron/personal-secrets.mjs`) and the skill text of each *enabled* skill of each chosen bot,
  matched for home-folder paths (`hiddenFoldersIn`). Rust has no reader of a bot's skills with their enabled state.
* `parseStoredMcpServer`, `isRemoteMcpServer`, `runsHere`, `addressHere` and `canUseMcpServer` (tool scope): the MCP
  registry's parsing of `config.json`'s servers and `cloud-connections.ts`' judgement of which run only on this computer.
* `isOllamaServer` and the engine names for a model that stays on this computer.
* `teammatesOf`: `mentionedBots` over a bot's standing instructions, section keys, and the 30-day hand-off window.

Each of these needs its own differential before the answer can be called the same.

## Integration check

After merging: a file part asked of a named pipe waited for ever (the added unit test hung for over nine minutes before the change); it now answers 404 `no such bot file`, and the test passes. Node opens the pipe without a check and, by its code, would wait too; that was not run. Merged tree on macOS: every Rust test target passes with 0 failures, Clippy clean on three feature sets; 398 differential tests over cloud-send, moves, pairing, readiness, conversations and the phone baseline: 391 pass, 2 fail (`paired` and its parent), 3 skipped, 2 todo. Not run on Linux.
