# Strangler proposal: Rust in front, pinned Node behind

**Decision 2026-12-18: rejected.** The user chose full Rust over the strangler, because splitting routes leaves Node and Rust both writing `bots.json` and `messages.db` (risks below). Kept as the record of why.

Status: design only, nothing built or run. Everything below was read from the code at
`rust/merge-0700` (97634325) and from pinned Node `0674580efe916bd6853dcaa52ec452f4b052f10b`
(`git cat-file`, `git grep`), plus the evidence files named in each row. "Read" means read, not run.
No user data was touched.

The desktop host is the separate private C++/Slint app (`docs/plans/desktop-host-migration`). This
document plans only the server side; wherever the host appears it is "the host", whatever it is built from.

## 0. Summary and where I disagree with the brief

The approved idea is: Rust serves the routes whose differential against pinned Node passes, and
proxies every other route to Node.

A route-by-route split is sound for stateless routes. It is **not safe for routes that share files**,
and the conversation path shares two files with the rest of Node:

1. `bots.json` (format 2) or `registry.db` (format 3) is the roster. Pinned Node keeps the roster in
   memory (`server/store.ts` `this.bots`, loaded once by `JsonRegistry.loadBots`,
   `server/registry-store.ts:136`) and rewrites the whole file from that memory. Rust's send on a
   format-2 directory rewrites `bots.json` too (registry row "Inline (format 2) sends"): `cwd`,
   `lastInstanceId`, `resumeCursors`, `askedAt`, first-message `title`. The next Node roster save
   (`store.patchBot` has 17 call sites under `server/routes`, `patchTask` 12) writes Node's stale copy
   over them. Result: a lost Claude session cursor and a lost conversation title, silently.
2. `messages.db` receives rows from Node on paths that are not requests: routines, webhooks, check-backs,
   bot-to-bot messages and every non-Claude engine's turn (`store.appendMessage`, 8 route call sites, plus
   the schedulers). Rust dispatch exists only for Claude (`OMB_CLAUDE_DISPATCH=1`).

The lease does not prevent this. It excludes other *instances* of the app from the directory, not the
delegated child from the owner (section 3).

So I recommend the strangler with one extra rule, **a file has one writing process; the other process
reaches that state only through the owner's HTTP API**, and I split the work so that rule holds at every step:

| Step | What ships | Node patch needed |
| --- | --- | --- |
| S0 | Rust front with the proxy and an allowlist; Node tenant started for families that touch no shared file. | none |
| S1 | Rust owns roster-read, messages, turns and auth for ordinary directories. Node-owned families that need the roster answer an explicit 501 until S2. | none |
| S2 | Node tenant gets a flag-guarded patch set (N1 to N4, section 6). Roster-mutating and message-writing Node routes become reachable. | yes, small, each pinned by a differential |

S0 and S1 are what P0 needs (send, receive, Stop, reconnect). S2 is the long tail and is where the two-writer
risk is paid for. Decision I need from the user: accept 501 for the Node families that need the roster during
S1 (they are already fixed-answer empties today, see section 1.3), or fund the S2 patches before widening.

## 1. Which routes Rust keeps

### 1.1 Rule

A route is Rust-owned only when all hold:

1. It is mounted in the **default** build. Routes compiled only with `contract-fixture` (`compat.rs`,
   `task_writes.rs`, `fixture_turn.rs` in `backend/rust/src/workspace.rs:11-47`) are not shipped, so they
   are Node's today even where a differential passes.
2. A differential against pinned Node covers it, on a **format 2** directory when it touches the workspace
   (ordinary pinned-Node installs write format 2: registry row "Ordinary pinned-Node installs never reach
   data format 3").
3. No open "Blocks enabling" row in `verification/deviation-registry.md` covers it.
4. All data it reads and writes is Rust-owned (section 3), or it only reads data Node writes by re-reading the
   file on each request.

The proxy uses an **allowlist** of (method, path pattern) pairs for Rust. Anything not listed goes to Node.
Routes Rust happens to mount but does not own stay unreachable, so a route that appears in Rust by accident
cannot change ownership.

### 1.2 Every route Rust mounts today

Source: `.route(` calls in `backend/rust/src`. Gating column: D = default build, F = `contract-fixture` only,
X = only with `OMB_CLAUDE_DISPATCH=1`.

| Route | Gating | Owner at S1 | Evidence |
| --- | --- | --- | --- |
| `GET /api/health`, `/.well-known/openmausbot/environment`, `GET /api/edition`, `/api/seats`, `/api/time-zone`, `/api/workspace/banner`, `/api/team-library/catalog`, `/api/team-library/teams/{slug}`, `POST /api/share/import` (preview only) | D | Rust | `differential/desktop-readiness.test.mjs`, `public-health.test.mjs`, `hosted-independence.test.mjs` |
| `/api/stop-line` | D | Rust | `differential/stop-line.test.mjs` |
| `/api/auth/session`, `/pair`, `/pairing`, `/pairing/{id}`, `/sessions`, `/sessions/{id}`, `/logout`, `/stream-ticket`, `/api/pair` | D | Rust | `verification/mobile-standalone-baseline.test.mjs`, `mobile-direct-baseline.test.mjs`, `differential/limit-reset-authority.test.mjs`. Store: `sessions.json` (`standalone_sessions.rs`) |
| static files `/{*path}` | D | Rust | `desktop-readiness` (`GET /` 200 seen in `verification/baselines/2026-12-17-p0/desktop/chat-ui-requests.json`) |
| `GET /api/bots`, `GET /api/bots/{id}`, `GET /api/events` (SSE) | D | Rust for reads **only after** roster is read per request, see 3.3 | `differential/snapshot-resume.test.mjs`, `public-health.test.mjs`, `tests/sse_replay.rs`, `projection-corpus.test.mjs` |
| `GET /api/threads/{id}/messages` (+`/{message}/image`, `/tool`), `/api/threads/{id}/goals`, `/api/groups/{id}/threads/summary` | D | Rust | `projection-corpus`, `inbox-reads`, `conversation-writes` |
| `GET /api/inbox`, `/api/inbox/count` | D | Rust | `differential/inbox-reads.test.mjs`, `mobile-inbox-baseline.test.mjs` |
| `GET /api/notifications`; `POST /api/notifications/read-all`, `/clear`, `/{id}/read` | D | Rust | `projection-corpus`; registry row "Default-build write routes that already match Node's status" (audit, not a committed test) |
| `GET /api/search` | D | Rust | `differential/search-reads.test.mjs` |
| `GET /api/bot-moves/{id}`, `/{id}/size` | D | Rust | `move-state.test.mjs`, `move-size.test.mjs` |
| `GET /api/decisions(.csv)`, `/api/admin-activity(.csv)` | D | Rust | `conversation-writes`, `task-writes` (admin-activity) |
| `GET /api/config`, `/api/instances`, `/api/instances/hidden` | D | Rust | `mobile-provider-baseline.test.mjs`, `tests/provider_fleet.rs`, `settings_status.rs` |
| `GET /api/limit-resets` | D | Rust | `differential/limit-reset-authority.test.mjs`. The `POST` variants (`/after-reset`, `/continue`, `/release`) are F: Node |
| `POST /api/push/activity` | D (`phone_activity`) | Rust | `mobile-standalone-baseline` |
| `POST /api/bots/{id}/read`, `POST /api/bots/{id}/tasks/{thread}` (switch) | D | Rust | registry rows "Verified": `marking a conversation read ... matches pinned Node`, `switching a conversation ... matches pinned Node` |
| `PATCH /api/bots/{id}/tasks/{thread}` | D | **Node** | registry row "Gap": only title, pin, 400 and 404 compared; archive, snooze, link not |
| `POST /api/bots/{id}/respond`, `/api/threads/{id}/respond`, `/api/bots/{id}/interrupt`, `POST /api/bots/{id}/messages`, `/api/bots/{id}/bot-api(/{action})` | X | **Rust for Claude bots, only when the switch is on**; Node for every other engine | `differential/state-sequences.test.mjs`, `conversation-writes.test.mjs`. Blocked by three "Blocks enabling" rows (ask-grants, `.env` read #9726, `ps` identity) |
| `POST /api/bots/{id}/context`, `DELETE /api/bots/{id}/queue/{queue}`, `POST .../queue/{queue}/steer`, `POST /api/groups/{id}/interrupt`, `/api/groups/{id}/messages`, `/api/groups/{id}/queue/{queue}(/steer)` | F | Node | registry row "A queued chip cannot be cancelled or steered on the default build" |
| `PATCH/DELETE /api/bots/{id}`, `POST /api/bots/{id}/tasks`, `/active-branch`, `/api/groups/{id}/tasks(/{thread})`, `/api/share/export`, `/api/share/{id}(/save,/download)`, `POST /api/share/import` (install), `/api/attachments`, `/api/files`, `/api/presence/active` | F | Node | `differential/task-writes.test.mjs` passes on the fixture build only |
| `/api/live/*`, `/api/inbox/read-all`, `/api/inbox/{id}/{action}` | F (`compat.rs`) | Node | `mobile-inbox-baseline.test.mjs` runs on the fixture build |
| `/api/companion/pairing`, `/api/companion/devices/{id}`, and `/v1/e2e` (noise WebSocket) on the Companion LAN listener | D (`companion-direct`) | Rust | `tests/companion_direct.rs`, `companion_noise.rs`, `device_store.rs`, `mobile-direct-baseline.test.mjs` |
| `/api/internal/{*rest}` (harness MCP) | D | Rust for Rust-spawned engines, by port, see 2.5 | `tests/harness_mcp.rs`, `verification/harness-mcp-catalog.mjs` |

### 1.3 Routes Rust answers with a fixed body today

Registry row "Fixed-answer shell routes the chat UI calls": `/api/routines`, `/api/webhooks`, `/api/brand`,
`/api/themes/active`, `/api/announcements`, `/api/app-triggers`, `/api/connectors/connected`,
`/api/connectors/catalog`, `/api/published-apps`, `/api/phones`, `/api/setup-import`, `/api/live/call`,
`/api/auth/extension-login`, `/api/auth/cli-login`, answering Node's empty 200 on a seeded workspace
(`the chat UI's shell reads answer like pinned Node`). Under the strangler they stop being faked: the
allowlist leaves them out and Node answers for real. That changes behaviour (for example
`/api/webhooks` `ingress.available` goes from `false` to `true`), so S0 keeps Rust's fixed answers for the ones
that need the roster until S2.

Seen on the packaged-layout launch with a Node-seeded directory, not in the registry yet:
`/api/bots/{id}/memory/capacity`, `/api/diagnostics/storage`, `/api/threads/{id}/job` answer 404;
`/api/diagnostics/launch`, `/api/window-prefs` answer 405 (`chat-ui-requests.json`). They fall to Node
under the allowlist.

### 1.4 Routes Node keeps (everything else)

Pinned Node has no route table: `server/index.ts` has one `handleRequest` (lines 12422 to 14482, about 2,000 lines) plus 171
modules under `server/routes/`. A regex pass over the pinned `server/` found about 560 distinct `/api` and
`/.well-known` patterns (over- and under-counts). By family, largest first: `bots` 68, `threads` 15, `groups`
13, `team-*` 11 (more under other spellings), `auth` 11, `cloud-send` 8, `phones` 6, `shared-computers`
5, `workspace-backup` 4, `routine-runs` 4, then one to three each for `tts`, `slack`, `routines`, `webhooks`,
`local-apps`, `browser`, `computers`, `github`, `logins`, `vault`, `updates`, `usage`, `sync`, `theme-assets`
and many more. All of these are Node-owned by default. An authoritative list needs a generated
inventory (a script that walks `handleRequest` and the route modules); I propose it as step S0.1 rather than
trusting my regex.

## 2. The proxy

### 2.1 Which process is in front

Rust, on the port the host and the UI already use. Reasons: Rust already owns the auth, the lease, the
Companion LAN listener (which forwards phone requests into Rust's own router in-process,
`companion_host.rs` `attach`) and the SSE stream the UI relies on. A Node-in-front design would put the
Companion and phone pairing behind a process that does not implement them.

Node runs as a **tenant**: bound to `127.0.0.1` on an ephemeral port chosen by Rust, never exposed to the
host, the LAN or the tunnel.

### 2.2 Mechanism

An axum layer above the existing router:

1. Match `(method, path)` against the Rust allowlist. Hit: the existing handler. Miss: forward.
2. Forward with `hyper` client over loopback, streaming both bodies (no buffering: Node's uploads and long
   replies are large), preserving status, headers, `Content-Length`, `Content-Encoding`, cookies and
   `Set-Cookie`.
3. WebSocket and `Upgrade` pass through as a tunnel (Node serves noVNC-style panes and the live-call
   socket; the Rust-owned `/v1/e2e` stays Rust's).
4. Timeouts: none on SSE and upgrade; a connect timeout (2 s) and a response-header timeout per route
   class on the rest. Node down gives `502` with a JSON body `{error:"node_tenant_unavailable"}`, never an
   empty 404 (matches the explicit-error rule for bridges).
5. Request and response bodies are not logged. Credentials are in headers and bodies of Node-owned routes
   (provider keys, vault): the proxy must not log them. The existing Rust redaction applies to logs.

Not found by me and therefore an open question: whether any Node route depends on the request's TCP peer
address other than for loopback trust (see 2.3). `networkPeer`, `ipcPeer` and `PROXY_HEADERS` in
`server/auth.ts` are the ones I read.

### 2.3 Auth and who counts as the owner

Pinned Node decides "owner" from the Host header plus a loopback peer plus absence of proxy headers
(`isProxied`: `x-forwarded-for`, `forwarded`, `x-real-ip`, `cf-connecting-ip`, ... or a non-loopback or IPC
peer, `server/auth.ts`). A forward from Rust over loopback with no such headers is therefore indistinguishable
from the owner.

This is the main security hazard of the design: **a remote caller must never reach Node looking like the
owner.** Rules:

- Rust authenticates first (session cookie, pairing, Companion device, desktop token) and strips inbound
  `Cookie` for sessions it issued, plus every `PROXY_HEADERS` name and `x-openmausbot-companion`, before
  forwarding.
- Only a caller Rust has classed as the **local owner** (loopback peer, no proxy header, Host loopback, the
  same test Node applies) is forwarded as owner-looking.
- A caller with a paired or Companion session reaches Node **only on a per-route allowlist of client-scope
  routes** (start from `backend/rust/src/companion/direct/origin.rs`, which already lists the paths a phone may
  use, for example `/api/bots`, `/api/files`). Everything else for such a caller is `403`, decided in Rust.
  Without Node patch N1 (6), Rust is the only enforcement point for scope on Node routes, so the allowlist
  must be exhaustive per route, not a pattern.
- `sessions.json` is written only by Rust. Node uses the same path (`server/index.ts`, `join(DATA_DIR, "sessions.json")`; the doctor's
  `secret-modes.ts` and the backup preserve list name it too), so Node must not run its pairing routes:
  `/api/auth/*` is in the Rust allowlist and the Node copies are unreachable (`404` from the proxy, not
  forwarded).
- Companion and desktop tokens: the desktop mutation token travels to Rust on stdin (existing
  `electron/rust-server-child.mjs`). It is **not** given to the Node tenant; Node receives its own random
  token from Rust, and Rust adds it only on forwards it has authorised as owner.

### 2.4 SSE (`/api/events`)

One stream, one owner: Rust. A client opens it once and gets a single ordered sequence with cursors
(`<epoch>:<seq>`, as seen in Node's `/api/bots` response, `6cec3756:2`).

- Rust-originated events (its writes) are stamped directly.
- Node-originated events (a bot renamed through a forwarded `PATCH`, a routine that posted) reach Rust by
  Rust subscribing to the tenant's `/api/events` with the tenant token and **re-stamping** them into Rust's
  sequence. Rust keeps the ring for resume; on a Node restart or a gap it emits the same `reset`/snapshot
  event the UI already handles for an unknown cursor (`tests/sse_replay.rs`, `snapshot-resume.test.mjs`
  cover Rust's resume; the re-stamping path is new and needs its own differential).
- Reading the roster per request, not from a startup projection (3.3), is what keeps `GET /api/bots` right
  after a Node write. The event is a prompt to redraw, not the data.

### 2.5 `/api/internal/*`

Both servers expose it to the engines they start. Rust-spawned Claude calls Rust's harness port; a
Node-spawned engine calls the tenant's own port. They are not shared: the allowlist does not route
`/api/internal/*` from the public port, and each side hands its engines its own base URL. Needs a test that a
Rust-run turn never carries the tenant's URL and the reverse.

### 2.6 Companion and phone pairing

- Pairing, device registry (`devices.json`, Rust `DeviceStore`) and the noise-encrypted `/v1/e2e` channel
  stay Rust's. The Companion LAN listener forwards into Rust's origin router, so the proxy layer must wrap
  **that** router, not only the desktop port, or a phone asking for a Node-owned route gets a 404 where it
  used to get an answer.
- The Node Companion process (`companion/`) is a separate server that talks to the desktop server with the
  desktop token and the `x-openmausbot-companion: 1` mark (`fromPairedDevice`, `server/auth.ts`). On Rust the
  token is honoured by the default build (registry row "Stricter than Node: Companion headers without the
  token, or with an Origin", pinned by `the default build honours the desktop Companion token like pinned
  Node`). With the strangler, Node-owned routes called by that Companion arrive at Rust first and are
  forwarded under the same scope allowlist as 2.3. Whether the Node Companion keeps running beside Rust-direct
  is a product decision I have not seen made; the Android milestone uses Rust-direct, which is what
  `mobile-direct-baseline` covers.
- Android 3.0.2 pairing against the Rust server is Gate 3 of the P0 run and is not evidence for any
  forwarded route.

## 3. Sharing the data directory

### 3.1 The lease

Both implementations use the same record (`openmausbot-server.lease`, a hard link created with `linkat`,
`backend/rust/src/workspace_lease.rs`; Node `electron/data-dir-lease.mjs` and the server's own copy) and a
delegation: the holder passes `OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE` (`<pid>:<token>`) and a host-identity env
to **one** child, which claims a subordinate lease in `.openmausbot-server-child/`. `acquire_delegated`
requires the capability's pid to be the child's direct parent (`getppid`). Invariants L1 to L5 in
`verification/state-invariants.md` hold for this; L3 ("at most one holder, across Rust and Node") is tested
for sequential holders and modelled in TLA+, not for two concurrent children.

Consequences for the design:

- There is exactly **one delegated slot**. The host cannot hand slots to both Rust and Node.
- So Rust is the slot holder under the host (as in `electron/rust-server-child.mjs` today) and issues a
  second-level capability to the Node tenant: Rust acquires the delegated lease, then spawns Node with a
  capability naming **Rust's** pid and token. Node's child-side delegation check must accept a parent that is not the
  host. I did not read that check on the Node side; this is spike S1 below. If Node requires the
  parent to be the lease's root holder, the alternative is that Rust takes the root lease itself (the host
  does not hold it for this mode) and delegates to Node, which is the exact shape both sides already
  implement.
- The lease says who may be in the directory. It does **not** serialise writes between the owner and its
  delegate. Nothing in the lease makes two writers safe.

### 3.2 Formats

- Ordinary installs are **format 2**: `DATA_FORMAT = { writes: 2, reads: 3 }` in pinned Node, so every start
  re-stamps format 2 and mirrors the roster into `registry.db` in `shadow` mode. A real Node 0.1.204
  directory has `bots.json`, `registry.db` (mirror), `messages.db`, `bursts.db`, `runtime.db`, `config.json`,
  `sessions.json`, `owner-routines.json`, `local-apps.json`, `engine-runs/`, `events/`, `providers/`,
  `attachments/`, `bots/`.
- Rust reads format 2 and settled format 3, and on a format 2 directory writes sends into `messages.db` and
  `bots.json` (registry rows; `pinned Node opens a format 2 directory after Rust sent in it and its mirror
  verifies` is the pinning test; it is sequential, Rust then Node).
- Nothing in either implementation writes format 3 on an ordinary install, so S0 to S2 stay on format 2.
  Moving to format 3 is a one-way data decision owned by the Node side; the strangler does not take it.
- Rust refuses to start on a save Node left unfinished (`pending registry recovery`, registry "Gaps" row), so
  a Node crash mid-save blocks the front until Node settles it. Rust then must not simply fail: the front
  starts the tenant first once to settle, then starts itself (lifecycle step in section 4).

### 3.3 File ownership

Files Rust references, from a grep of `backend/rust/src` against a real Node-created directory:

| File | Writer | Other process may |
| --- | --- | --- |
| `bots.json`, `registry.db`(+ `registry-history.json`) | **Node** (S1 and S2) | Rust reads on each request; no cached projection. Rust does not write it. |
| `messages.db` | **Rust** for Claude-bot threads, **Node** for other threads | Both read. Same-file writers: see risk R2. |
| `config.json` | Node | Rust reads per request (`/api/config`, `/api/instances`). |
| `sessions.json`, `devices.json` | Rust | Node must not read-then-write. |
| `default-bot.json`, `data-format.json`, `environment-id` | whoever creates the directory | read-only afterwards. |
| `engine-runs/`, `bursts.db`, `runtime.db`, `owner-routines.json`, `local-apps.json`, `events/`, `providers/`, `attachments/`, `bots/` | Node (Rust writes `attachments` only on F routes, `events` for its SSE log) | Rust does not read. |
| Rust-only side files (new: turn records, stop intents, dispatch state) | Rust | Node ignores; a rollback leaves them in place. |

Two things in Rust change for this table: the **roster projection must be read per request** (today
`projection::load_read_only` runs at startup and updates only through Rust's own writes), and Rust's
format-2 task-field write on a send must stop writing `bots.json` and go through Node (patch N2) or into a
Rust side file overlaid on read. These are the reasons S1 cannot claim the Claude send path on a mixed
directory without one of them.

## 4. Desktop process lifecycle

Today (my change, `electron/rust-server-child.mjs`, default Rust, `OMB_DESKTOP_BACKEND=node` rolls back):
the host forks one child and holds the lease.

Proposed:

```
host ─ spawns ─> omb-backend (Rust front, delegated slot holder, public port)
                     └─ spawns ─> node tenant (loopback ephemeral port, sub-delegated lease)
```

1. The host starts Rust only, passing the owner token on stdin and the lease delegation env, unchanged.
2. Rust acquires its lease, then **before listening** runs the Node tenant to health (`/api/health`) so it can
   settle a half-finished Node save (3.2) and so the first request can already be forwarded. Boot is the sum
   of both; the P0 desktop-readiness budget needs re-measuring (`verification/process-rss.test.mjs`: Node tenant
   RSS adds to the 30 MB Rust gate; the gate cannot hold with a resident Node, so the RSS claim is for Rust
   alone and a Node-resident build must be reported separately).
3. Rust supervises the tenant: restart with backoff (2 s, 4 s, 8 s, cap 30 s), a 502 JSON for requests while it
   is down, and an event so the UI can show "some features are restarting". Tenant crash does not stop the front.
4. Shutdown: the host's stop signal reaches Rust; Rust stops accepting, signals the tenant (SIGTERM, 10 s),
   then settles its own turns (existing durable Stop), then releases the lease. Order matters: Node must be
   gone before Rust releases, or the next owner sees a live delegated slot.
5. Host bridges: Node as a grandchild has no `process.parentPort` to the host, so the Node-side host IPC
   (`electron/` handlers for browser pane, cloud handoff, connected apps and the rest) is unreachable from it.
   Those 17 bridges are already `Gap` rows ("Desktop host bridges missing on the Rust backend"); the tenant
   does not make them worse and does not fix them. Giving the host a second channel to Node means the host
   spawns Node itself, which needs a second delegated slot (lease protocol change on both sides, and a
   pinned-Node patch). Not in S0 to S2.

## 5. Rollback to Node-only

Switch: `OMB_DESKTOP_BACKEND=node` (already in `electron/rust-server-child.mjs`), read at host start; a new
value `rust` (no tenant) and `rust-front` (this design) extend it.

Rollback procedure, with the host stopped:

1. Rust stop, then the tenant stops, then the lease is released (4.4). Verify `openmausbot-server.lease` and
   `.openmausbot-server-child/` are gone before step 2.
2. Start the host with `OMB_DESKTOP_BACKEND=node`. Node opens the directory as it opens a directory Rust
   wrote (pinned by `pinned Node opens a data directory first created by Rust and keeps its bot` and
   `tests/task_rollback.rs`, Node → Rust → Node on format 3; for format 2, the send test above).
3. Rust-only side files are left alone and ignored.

What rollback does not give back, all documented rows:

- A turn Rust cut off at shutdown is not resumed by Node (state-models O4, "Rollback after shutdown
  mid-turn"). Node shows the failed notice; the person sends again.
- `bots.json` key order differs from Node's (registry "Gap"); readers do not care.
- Data created by S2 Node patches (N2, N4) must remain readable by unpatched Node. Each patch must be shown to
  write only formats Node already reads, with a differential that opens the result in pinned Node.

Before the first Rust-front start on a real directory the host takes a copy of `bots.json`, `registry.db*`,
`messages.db*` and `config.json` (the same set `doctor-backups` and `./update.sh --rollback` cover) and the
rollback screen offers it. No user data was touched in producing this proposal; this step is a requirement for
the build, not something I did.

## 6. Risks

| # | Risk | Severity | Mitigation | Pinning test (to write) |
| --- | --- | --- | --- | --- |
| R1 | **Two writers on the roster.** Node rewrites `bots.json` from memory over Rust's task fields (lost `resumeCursors`, `title`). | Critical | Single roster writer = Node; Rust sends through patch N2 or a side file. Until then no Rust send on a directory Node has open. | Differential: Rust send, then Node `PATCH` of an unrelated bot field, then compare the task fields. Fails today by construction. |
| R2 | **Two writers on `messages.db`.** Node routines, webhooks, check-backs and non-Claude engines write the same file. SQLite WAL serialises each write, not the thread invariants T1 to T7 (one chain, one settle) which are proved for one process. | Critical | Thread ownership by engine at S1 (Claude threads Rust, others Node). Node must not start a turn on a Rust-owned thread (N3). | State-sequence test with both writers on one thread. |
| R3 | **Owner confusion through the proxy.** A remote caller forwarded over loopback with no proxy header becomes Node's owner. | Critical | 2.3: strip `PROXY_HEADERS`, forward owner-looking only for a local owner, client routes on an explicit allowlist, else 403 in Rust. | Test that a paired session reaching an admin-only Node route gets 403 from Rust, and that the tenant never sees `Cookie` for Rust sessions. |
| R4 | **Stale Rust reads.** A startup projection misses Node writes; the UI shows an old name or unread count. | High | Per-request roster read (3.3), event re-stamp (2.4). | `GET /api/bots` after a forwarded `PATCH`. |
| R5 | **Lease semantics on a second-level delegate.** Node may refuse a non-host parent; a crashed Rust leaves a live delegated slot. | High | Spike S1 first. Reaper rules L1 to L5 already cover a dead slot holder; macOS has the K1 counterexample for L6. | Extend `tests/lease_model.rs` with a Rust parent and Node child. |
| R6 | **SSE gap.** Re-stamped Node events lost on a tenant restart. | Medium | Reset event on any tenant (re)connect. | Kill the tenant mid-stream; the client resumes with a snapshot. |
| R7 | **Pairing split.** Companion devices in `devices.json` (Rust) and Node's Companion process disagree. | Medium | Rust-direct only for Android 3.0.2 (P0); Node Companion not started in front mode until decided. | `mobile-direct-baseline` against front mode. |
| R8 | **Silent behaviour change.** Routes Rust faked (1.3) start answering for real. | Medium | Keep fixed answers until the family is audited (S0). | Compare before and after per route. |
| R9 | **Boot time and memory.** Two processes. | Medium | Measure; claim the 30 MB gate for Rust only. | `process-rss.test.mjs` with the tenant. |
| R10 | **Credentials through the proxy.** Provider keys and vault bodies cross a new hop. | Medium | Loopback only, no body logging, tenant token per launch, never forward the desktop token. | Log scan test. |
| R11 | **Unreviewed Node patches (N1 to N4).** Each one is a deviation from the pinned oracle. | Medium | Flag-guarded (off unless `OMB_TENANT=1`), differential against unpatched Node with the flag off, listed in the registry. | Per patch. |

Node patches in S2 (all behind `OMB_TENANT=1`, none in S0 or S1):

- N1: trust an identity assertion from the lease parent (signed header) instead of inferring owner from loopback.
- N2: an internal endpoint for the roster task fields Rust sets on a send (`cwd`, `lastInstanceId`, `resumeCursors`, `askedAt`, `title`).
- N3: Node's dispatcher hands a Claude-bot turn to Rust (`POST /api/bots/{id}/respond` on Rust's internal path) instead of running it.
- N4: a reload hook so Node re-reads `registry.db`/`bots.json` after Rust writes it, if N2 is dropped in favour of a side file.

## 7. Plan and gates

| Step | Work | Gate before the next |
| --- | --- | --- |
| S0.1 | Generate the Node route inventory; classify each family as shared-file, side-state or stateless. | Reviewed list replaces 1.4. |
| S0.2 | Spike S1: Rust parent, Node child lease delegation. | Accepted by Node, or the root-lease alternative chosen. |
| S0.3 | Proxy layer with the allowlist, 502 JSON, upgrade pass-through, header stripping. | R3 test green. |
| S1 | Per-request roster read; Claude send path gated as in the registry; Node-owned roster families answer 501. | R1 and R2 either patched (S2) or the S1 scope limited to directories where Node is not running. |
| S2 | N1 to N4 behind the flag; widen the allowlist one family per change, each with a differential that opens the result in pinned Node. | Per family. |

Not done and not verified here: nothing above was run; Node's child-side delegation check for a non-host parent
(S1); whether Node needs the peer address anywhere else (2.2); the Node route inventory (1.4); the
re-stamped SSE path (2.4); the boot and memory cost (R9). The route table is read from source and the
differential test files' paths, not from a run of those tests.
