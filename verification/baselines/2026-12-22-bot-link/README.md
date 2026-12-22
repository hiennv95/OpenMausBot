# Bot link, bot move and move (B3)

Pinned Node is v0.1.213 (7e949472). Paths below are in its `server/` folder.

Status: a paired phone can now hold, advance and release a bot move on Rust, and Rust still advertises none of
`botLink`, `botMove` and `move`. The `paired` comparison of `verification/mobile-standalone-baseline.test.mjs` stays red.

## 1. What each capability promises a client

Node advertises them in `environment.ts:158-161`. A desktop-managed server with one owner (no sign-in list, no guests,
not a Cloud) gets `move: 1`, `botMove: 1` and `botLink: 3` together (`own-home.ts` `takesMove`, `bot-link-host.ts:207`
`accepts`). It does not get `botLinkDial` or `botLinkCommands`, which a server run by an operator gets. `paired` expects
exactly `botLink: 3, botMove: 1, move: 1` beside the `moveBack: 1` Rust already has
([mobile-red](regression.log) shows the diff).

### `botMove: 1` (`bot-moves.ts`, `routes/bot-moves.ts`, `routes/bots-create.ts:123`)

- Routes: `GET`, `POST`, `DELETE /api/bot-moves/:bot` and `GET /api/bot-moves/:bot/size`. Body of `POST`: `{ v: 1, state, team }`
  with `state` one of ten: `moving`, `returning`, `moved`, `arrived` (with `on`), `back`, and for places of the person's own
  `place-moving`, `place-returning`, `place-moved`, `place-arrived`, `repoint` (with `from`).
- Authority: the route table needs the admin scope (`request-auth.ts` `requiredScope`: not in `CLIENT_ALLOW`), so a client-only
  phone gets 403 `lacksScope` and a revoked or unknown one 401. The place states and `size` also need `owner(auth)`
  (`ownHome.owner`: an admin session on a one-owner server; or the desktop's main process). A paired phone that holds the
  admin scope passes both. The place states that begin a move (`place-moving`, `place-returning`, `repoint`) answer 409
  `shared` while someone else can sign in.
- Stored: `movedTo` and `hidden` on the bot in `bots.json` (and the thread-row copy), the bot's room memberships, and
  `bot-arrivals.json` for what each arrival did.
- Also promised, by the type's own words (`packages/phone-protocol/src/environment.ts:49-52`): "a bot made held from a
  `place-s…` or `computer-…` place", that is `POST /api/bots` with `arriving`, allowed only to a move (`movesIn`). Rust has
  no `arriving`. Where it is a standalone or desktop server that needs this too; `team-`, `my-cloud` and Cloud-only
  `cloudBotMove` are hosted and out of scope.

### `move: 1` (`cloud-send*.ts`, `routes/cloud-send.ts`, about 5,000 lines)

The one-time move of a computer's bots into this server: `GET /api/cloud-send` (comparison), `/chats/*` (chats by row),
`/manifest`, `/changes`, `POST /api/cloud-send/verify-secrets` (a Cloud home only), the files and lines it carries, and lines
its owner wrote stamped as the owner's (`cloud-send-arrived.ts`). The computer's app runs it (`electron/cloud-send-main.mjs`,
`electron/place-move.mjs:369` reads `botMove`). On a desktop-managed server it is what a move from another place into this
one needs. No part of it is in Rust.

### `botLink: 3` (`routes/bot-link.ts`, `bot-link/*`, about 2,500 lines)

- Routes: `GET`/`PUT /api/bot-link` (the switch, only the app on this computer: loopback and not a service),
  `POST /api/bot-link/pair` (the owner's session; issues a sign-in good for the link's routes alone), `POST /api/bot-link/sync`
  (the standing exchange, held open up to 25 s), `GET /api/bot-link/bots`, `GET`/`PUT /api/bot-link/file`. Not on a desktop:
  `PUT /api/bot-link/dial` (`botLinkDial`) and `GET`/`PUT /api/bot-link/commands` (`botLinkCommands`).
- Wire: frames `hello`, `handoff`, `result`, `done`, `cancel`, `bye` (`bot-link/protocol.ts`), header `x-omb-bot-link` level 3,
  at most 10 peers of each role, 1,500,000 bytes an exchange, a link ends after 30 days unused.
- Stored: `bot-link.json` (mode 600; first link, `links`, peers, thread names, work), `bot-link-ended.json`, and the sign-in
  sessions it issued in the session store.
- Authority: `single()` must hold on every pairing and exchange, and once someone else can sign in every link ends and its
  sessions are revoked. A link's sign-in reaches only `sync` and `file` (`linkSessionRefusal`). A place acts only on the kind
  it recorded when the link was made.
- Needs the hand-off machinery: stand-in bots (`link-<key>-<bot>` ids), a room that follows mentions, turns that run on behalf
  of another place, and `linkLineage`. A hosted Cloud's part (`botLinkInvite`, the Cloud end of `pair` and `sync`) is out of scope;
  what stays is the link between two of the person's own servers and computers.
- A dialing place calls another place's address: Rust must not do that by itself. Only a test with two loopback processes is allowed.

## 2. Slice 2: a paired phone holds, advances and releases a move

Node lets it, for a session with the admin scope (`both` comparison in `backend/rust/tests/differential/bot-link.test.mjs`).
Rust used to answer every phone with 401 `session_unknown`, since the route took only the desktop's owner header.

Change (`src/workspace/history/move_state.rs` `authorize`, `move_size.rs`, `src/standalone_sessions.rs`
`write_admin_session`): a bearer or cookie session is read with the admin scope, as `GET /api/workspace` already does. The
refusals are the session store's own (403 `lacksScope`, 401 revoked or unknown, 403 browser sessions only from their own page).
A phone passes the place states, which the desktop's main process alone did before. Everything else is the code that served the owner:
the 503 refusals and nothing written for what Rust cannot switch are unchanged, and a companion is still refused.

- [phone-red.log](phone-red.log): 12 of 12 fail before the change (401 where Node answers 200 or 403).
- [phone-green.log](phone-green.log): 12 of 12 pass, 0 skipped. Formats 2 and 3, a chat-only phone, an unknown token, an admin
  phone through hold, hold again, arrival, move, back, release and the place states, a revoked phone, then Node opening the
  folder Rust wrote and Rust the folder Node wrote.
- [phone-defect-client-writes.log](phone-defect-client-writes.log): Rust reads the write with a client scope instead of admin;
  4 of 12 fail at the first chat-phone refusal. Reverted.
- [regression.log](regression.log): bot-move-states, move-state, bot-move-size, desktop-readiness, companion-revoke-reconnect,
  mobile-standalone-baseline and standalone-network: 109 tests, 107 pass, 0 skipped, 2 fail, and the 2 are `paired` and its suite.

Not advertised: see 2b.

## 2b. `POST /api/bots` with `arriving` (slice 1)

Node: routes/bots-create.ts:123 onward. Rust: `src/workspace/bot_profile/arrive.rs`, `src/workspace/own_home.rs`, `create.rs`.

Who may send it, as Node does: the desktop main process (loopback owner header, no browser or companion headers) and an
admin phone, and each only on a server where `oneOwner` holds (no member on the sign-in list, at most one admin and that one
not an `@domain`). A chat-only phone gets 403 "forbidden: only a move makes a bot that arrives". A server with a member, two
admins or an `@domain` admin answers 409 "Other people can sign in here, ...". `takes_move` also refuses while a guest session
is unexpired. The environment variables `OMB_SIGNIN_EMAILS` and `OMB_SIGNIN_MEMBER_EMAILS` override the config's `signIn`,
as in Node; the test drives the config path (the env path reads the same list). `own_home.rs` repeats `Moves::takes_move`
from `move_hold.rs` on purpose: that file is being edited on the integration branch.

Body: Node's order of checks is kept (JSON object, `arriving` schema 400, own place 409, kept ids 400/409, model 400, bot
limit 409). Rust writes the bot with the kept id and thread, `hidden: true`, `movedTo` `{team, state: "moving", back, arrival,
had: {mcp: []}}`, no greeting, no `lastThreadOrderAt`, no mascot material, colour from the roster count, in format 2 and 3.
A refused try writes nothing and the same ids may be sent again. Rust answers 501 and writes nothing for what it does not
serve: any creation key other than `id`, `threadId`, `name`, `useDefaults: false`, `modelSelection`,
`requireAvailableModel`, `arriving`; an `effort` or `variant` in the model; a kept thread id that is not a UUID (the format 3
rows need one). `requireAvailableModel` is checked against the instances in config.json.

- [arrive-red.log](arrive-red.log): the test file against the binary built from 10805318: 14 of 14 fail.
- [arrive-green.log](arrive-green.log): bot-arrive (14) and bot-link (12): 26 of 26 pass, 0 skipped. The arrive file covers,
  for formats 2 and 3, callers refused, 37 bad bodies compared one by one with Node, a desktop arrival, repeats, id
  collisions, release, model-less and phone arrivals, restart, Node reopening Rust's data, and six sign-in lists.
- [arrive-defect-owner-facts.log](arrive-defect-owner-facts.log): `takes_move` skipped in `check`; 12 pass, 2 fail (the
  member list, both formats). Reverted.
- [arrive-regression.log](arrive-regression.log): bot-move-states, move-state, bot-move-size, desktop-readiness,
  companion-revoke-reconnect, mobile-standalone-baseline, standalone-network: 109 tests, 107 pass, 0 skipped, 2 fail, the
  two being `paired` and its suite. `POST /api/bots` was already on desktop-readiness' write allowlist.

`cargo fmt --check` clean; clippy `-D warnings` clean for the default build and `--all-features --all-targets`.
All `OMB_RUST_*_BIN` pointed at the worktree's own `target/default/release/omb-backend`, the contract one at `target/fixture`.
The bot-arrive file has no model difference left: Node keeps `claude-sonnet-5` when the instance offers it.

`botMove` stays unadvertised, though a phone can now hold, arrive, advance and release. Reasons: Node promises under
`botMove:1` that bots with routines, webhooks, app events or waits move too; Rust answers 503 and writes nothing for them, so
a client told `botMove: 1` would be offered moves that fail for those bots. `requireAvailableModel` is checked against
config.json only, not the engine registry Node asks, and creation refuses (501) several settings Node accepts. Even if those
were closed, `move: 1` and `botLink: 3` come together in `paired`.

No parser of outside bytes was added (the body goes through `omb_backend::json_input`), so no fuzz target; cargo-fuzz was not run.

## 2c. `botLink`, the part that needs no other place (commit after 534e3068)

Node: routes/bot-link.ts, bot-link/link-state.ts, link-peers.ts (`load`, `readEnded`), link-grants.ts, protocol.ts. Rust:
`src/bot_link.rs` (the bodies, the two files, the address rules; `cargo test --lib bot_link`, 4 tests),
`src/workspace/history/bot_link_local.rs` (the routes). Rust is desktop-managed, so as in Node (`kind: "computer"`) its
`/dial` and `/commands` answer 403 to everyone and `botLinkDial`/`botLinkCommands` are never advertised.

What the files hold (Node's zod, link-state.ts):
- `bot-link.json`, mode 600, written whole by temp file, fsync and rename (atomic.ts): `{v: 2, role: "dialer"|"acceptor", self: {id, name},
  origin?, token?, account?, sleeps?, dialed?, peers: {key: {place, bots[<=500], sessionId?, seenAt, kind?, level?}},
  threads, work, links?}`. A record that is not JSON, not `v: 2`, not valid, or whose `self.id` is not this place's identity
  reads as no link, and the file stays as it is (`readState(raw, own)`).
- `bot-link-ended.json`: an array of at most ten `{origin, token, at}`; each older than 30 days is dropped on reading; a list
  that fails the schema (more than ten, a wrong entry) reads as none.
- `bot-link-commands.json` (`{v: 1, places}`) belongs to a server or Cloud; a desktop-managed place never has one.

What Rust does with them, and does not: it writes none of them in this commit. It reads the ended list for `GET /api/bot-link`
(`{on: false, ended: [origins]}`) and decides only whether a record may be this place's own. A record that may be (`v: 2`, a
role, this identity, `peers`, `threads` and `work` objects) makes every route under `/api/bot-link` except `/dial` and
`/commands` answer 501 with nothing written; the record is not validated further, so a `v: 2` record with this identity
that Node would read as invalid is refused where Node says `{on: false}`. Rust never overwrites or removes a record.

Routes served, each compared with Node for the desktop's main process, no sign-in, a browser page, the Companion with and
without the desktop's token, an admin phone, a chat-only phone, an unknown token and a revoked phone:
- `GET /api/bot-link`, `PUT /api/bot-link` (`on: false`, `tunnel`, the word on a Cloud's sleep, and every 400 and 405), only for the
  desktop's own app (a phone gets 403); `GET /api/bot-link/bots` (`{bots: []}`).
- `POST` and `DELETE /api/bot-link/pair`: the owner check (an admin phone where one person signs in, never the desktop),
  405, the guest/member refusal (403 "no longer one person's own"), 400 for the body and for a missing `kind`, 403 for `invite`.
  `DELETE` with nothing linked answers `{ok: true}`.
- `/sync` and `/file`: 403 "This link is off" for every caller that passes the auth layer.
- Bodies are bounded as in Node (16 KiB for the switch and the pairing: 413 `body too large`).
- A server with a member, two admins, an `@domain` admin, one admin and a member, one admin by address, nobody, and a guest
  session in `sessions.json`: same answers as Node (the guest list is read from the file; Rust cannot create a guest).

Refused with 501 and nothing written: turning a link on (`on: true`, after Node's own 400s), a pairing that would succeed,
and the word "awake" with `heardAt` for an origin in the ended list (Node would send that Cloud its goodbye; Rust dials nothing).

- [link-local-red.log](link-local-red.log): the test file against the binary built from 534e3068: 60 tests, 2 pass, 58 fail, 0 skipped.
- [link-local-green.log](link-local-green.log): 60 of 60 pass, 0 skipped: formats 2 and 3; 8 callers over 53 requests; six sign-in lists
  and a guest; ten file scenarios (no record, not JSON, version 1, another place's, this place's own link, ended links fresh, old,
  eleven, malformed, not JSON) with the files byte-identical afterwards.
- [link-local-defect.log](link-local-defect.log): the single-owner check skipped before a pairing; 56 pass, 4 fail (the guest, both formats). Reverted.
- [link-local-readiness.log](link-local-readiness.log): desktop-readiness, 11 of 11, with `PUT /api/bot-link` added to its write-route allowlist
  (Node serves it; Rust answers it and writes nothing). [link-local-regression.log](link-local-regression.log) is the wider run made
  before that line was added: 199 tests, 196 pass, 0 skipped, 3 fail: the allowlist, and `paired` with its suite.
- Not run: the fuzz target `fuzz/fuzz_targets/bot_link_bodies.rs` (cargo-fuzz is not installed, and the target was not compiled).

## 3. What is missing, in order

1. `botMove: 1`: serve the bots with routines, webhooks, app events or waits (Node moves them; Rust 503s) and the 501 creation settings, then advertise.
2. `move`: `cloud-send` comparison, chats by row, manifest, changes and the arrival of lines stamped as the owner's (`move: 1`).
3. `botLink`, after 2c: writing `bot-link.json` and `bot-link-ended.json`, `pair`, `sync`, `bots` with real peers and `file` between
   two loopback processes, the link sessions Rust's session store does not hold yet, then hand-offs.
4. Advertise `botLink: 3`, `botMove: 1` and `move: 1` together; `paired` goes green then and not before.

Browser-cookie sessions of the admin scope also pass the new gate for `GET`; for writes they must come from the page's own
origin, as Node needs. No test drives a cookie session here.

No parser of outside input was added: the bodies still go through `move_body::read`. No fuzz target was needed.

## Who owns the place, for a phone

In review, the first version let an admin phone read a bot's size where other people sign in. Node counts an admin phone as the owner only where one person signs in (`own-home.ts` `oneOwner`: no members, at most one admin named by address). The same missing check covered the place states. Rust now applies that rule to both. Desktop requests are unchanged.

`owner-red.log`: before the fix, 3 of 4 sign-in lists fail (members, two admins, a whole domain), each at the size route, which the test asks first. `owner-green.log`: after it, `bot-link`, `bot-move-states`, `move-state`, `bot-move-size` and `desktop-readiness` pass, 99 of 99, 0 skipped. Lists were set in `config.json`; the environment variables that override them were not compared.

## The accepting side of pairing

Test: `backend/rust/tests/differential/bot-link-pair.test.mjs` (30 tests: formats 2 and 3; pinned Node and Rust over copies of one seeded root).

What Rust serves now (Node `routes/bot-link.ts:351-396`, `bot-link/link.ts:786-802`, `host/bot-link-host.ts:178`):

- `POST /api/bot-link/pair` from an admin phone on a one-owner server: issues a link sign-in (`userId: "bot-link:<computer id>"`, the phone's scopes, label `Bot link · <name>`, the store's own lifetime), writes `bot-link.json` (`{v:2, role:"acceptor", self, peers, threads, work}`, mode 600, tmp file, fsync, rename, under the workspace lease) and answers `{token, place}`. A second pairing of the same computer replaces its sign-in; ten computers fit, the eleventh is 409.
- `DELETE /api/bot-link/pair[?computer=id]` unlinks one computer or all, revokes their sign-ins and removes the record with the last peer.
- `GET /api/bot-link` for such a record: Node's status (`peers`, `links` in JavaScript key order: array-index keys first, which `peerKey` hex strings such as `60750991` are; `bots`, `waiting`, `online:false`).
- `bot-link.json` is read with Node's whole `stateSchema` and `readState` (`bot_link::read`). A record Node rejects (not JSON, version, shape, another place's id, a place linked to itself) is no link, so Node's `{on:false}` is what Rust answers. A record Node reads that Rust does not serve (a place this one asks, a lapsed link, a `links` map) stays 501 and nothing is written over it, which `a record Rust cannot read is never written over` checks for a record that is not JSON and one of version 3.
- Anything else that is not an admin phone on a one-owner server: unchanged refusals, writing nothing. `single()` false at pairing is 403 NOT_OWN, as Node; at a sync it also unpairs every link, as `stillOwn` does.

Link sign-ins (`standalone_sessions.rs` `issue_link`, `link_session_of`, `revoke_link`; `workspace/history/bot_link_local.rs` `guard`):

- A tower layer over the whole router (applied in `main.rs`, so Companion and every other merged route is behind it) lets a link bearer reach `POST /api/bot-link/sync` and `GET`/`PUT /api/bot-link/file` only. Any other method or path, declared or not, answers 403 "This sign-in is only for the link between a computer and its Cloud.", as Node's `linkSessionRefusal` (`routes/bot-link.ts:84`) does. The record carries `userId`, so the existing `local_session` rule already keeps it from authenticating anywhere else.
- `the link's sign-in reaches only sync and file, on every route` reads every `.route("…")` of `src/**/*.rs` (96 paths, the declared route list), and sends each of GET, POST, PUT, PATCH, DELETE with the link bearer (the event streams too): every one is 403 with that message. The one defect tried (the layer lets any path through) fails 2 of 30 tests (the walk, both formats).
- Revoking: unlinking one computer, pairing it again, ends its sign-in, and Node and Rust answer the same afterwards (`unlinking one computer…`, `pairing again…`). After a second admin signs in, a pairing and the record are the same as Node's (`a second admin…`); the sync that would then unpair the links (`ends_when_shared`) is not exercised by a test. A guest at pairing time is 403 NOT_OWN in `bot-link-local.test.mjs`.
- Persistence: a restart keeps the record and the sign-in (`a restart keeps the link and its sign-in`). Node reads the record and sessions Rust wrote and Rust reads Node's, formats 2 and 3 (`each side reopens the other's link`, 4 cases, with `self.id` rewritten to the new place's id because a record is only this place's own).
- No token appears in `bot-link.json`, in `GET /api/bot-link`, or in Rust's stderr (checked in the test). `sessions.json` holds the hash only, as Node does.

What a Node dialer reads (`dial.ts` `exchange`, about lines 225-310): `401` or `403` from sync sets `needsPairing` and stops the loop; any other non-OK status is `throw new Error("<far> answered <status>")`, logged "could not be reached…; trying again in N s" with backoff, and the link stays paired. So a refusal that is "try later" exists: Rust answers a valid link sign-in on `sync` and `file` with **503** and no power header (Node parks only on 503 with its power header saying asleep, and only for a Cloud-kind peer), after checking the body as Node does (400 "send { ack, frames, wait }" for a body Node's `syncRequest` rejects; 4 MiB limit) and that the session belongs to a peer (403 "This link is off" otherwise, as Node). I read this in the source; no real Node dialer was run against it, because Rust's pairing is not advertised, so no dialer is offered a Rust place yet.

Not done: `sync` and `bots` against a real Node dialer, `file`, the dialing side, hand-offs, `move`. `botLink`, `botMove` and `move` stay unadvertised and `paired` stays red.

Logs:
- [pair-red.log](pair-red.log): the test file against the binary built from cdb616c0: 26 tests, 2 pass, 24 fail, 0 skipped.
- [pair-green.log](pair-green.log): 30 of 30, 0 skipped.
- [pair-defect.log](pair-defect.log) (cut of the run, scrubbed): the layer allowing every path: 26 pass, 4 fail. Reverted.
- [pair-regression.log](pair-regression.log): bot-link-local, bot-link, bot-arrive, bot-move-states, move-state, bot-move-size, desktop-readiness, companion-revoke-reconnect, mobile-standalone-baseline, standalone-network: 201 tests, 199 pass, 2 fail (`paired` and its parent), 0 skipped. `bot-link-local` was changed: a desktop owner on `pair`, `sync` and `file` is now 403 (Node checks the owner first), and a record of this place's own acceptor link is served like Node (a dialer record stays 501).
- [pair-clippy-default.log](pair-clippy-default.log), [pair-clippy-all.log](pair-clippy-all.log): clippy `-D warnings` clean, default and `--all-features --all-targets`; [pair-unit.log](pair-unit.log): 5 unit tests of `bot_link`. `cargo fmt --check` clean.
- Not run: `fuzz/fuzz_targets/bot_link_bodies.rs` now also feeds `bot_link::sync`, `read`, `status` and `unpair`; cargo-fuzz is not installed and the target was not compiled.

## The accepting side of `sync` and `bots`

Tests: `backend/rust/tests/differential/bot-link-sync.test.mjs` (21 tests) and the extended `bot-link-pair.test.mjs` (40). A real pinned Node dialer (a second Node server, `PUT /api/bot-link` with a token Rust issued) runs against Rust over a loopback proxy that counts what crosses.

**Dialer finding, run and not only read.** [dialer-503-probe.mjs](dialer-503-probe.mjs) against the previous Rust (sync answering 503): 3 sync posts in 8 s (each preceded by the identity check), `needsPairing:false`, link kept, `online:false`; [dialer-503-probe.log](dialer-503-probe.log). A 403 from Rust ends the dialer's link as unpaired: the sync test unlinks from Rust while the dialer holds, and the dialer reports `needsPairing:true` at once.

Served (Node `routes/bot-link.ts:398-450`, `link.ts` `take`, `accept`, `sessionStarted`, `link-peers.ts` `prune`, `outgoing`):
- `POST /api/bot-link/sync` for a link sign-in: strict body, 4 MiB; the level header is read only after the sign-in is known to be a link's; answers `x-omb-bot-link: 3` and `{session, frames:[{seq, frame}]}`; held up to `wait` (at most 25 s) while nothing is outgoing, ending at once when the place is unlinked, signs in again, asks again, or hangs up; at most 500 frames and 1.5 MB an exchange; acknowledged frames are dropped, unacknowledged ones sent again; `session` is new for each run of the process, so a restart makes the dialer start a new session.
- Frames, parsed as Node's strict `frameSchema` (one that does not parse is dropped): `hello` (kept in the record), `handoff`, `result`, `done`, `cancel`, `bye`.
- A hand-off is **refused in the protocol's own way**: a kept work row and a `result` frame `{ok:false, outcome:"refused"}` that is sent again until the place says `done`. Nothing is started, no thread or message is made (the test compares `/api/bots` before and after). A hand-off with files is refused the same way. Rust offers none of its bots in its hello until it can run their work, so a Node dialer lists none of them.
- `GET /api/bot-link` has `online` (45 s after a sync, as Node) and the places' bot counts; `GET /api/bot-link/bots` lists the bots places told Rust about, as Node does.
- Unlinking one place or all (`DELETE`, `bye`, a sign-in that stops being one person's own) drops what waited for it and ends its held requests with 403 "link is off". A record with work that has not ended (Node wrote it, Rust never runs work) is read as one Rust does not serve: 501 for the app, 503 "try later" for the place, nothing written, since Rust cannot stop that work.
- What the process keeps in memory belongs to one workspace's routes (`Reads.link`), holds only places the record names, caps what waits for a place at 2,000 frames (oldest dropped; a new session sends the unacknowledged results again from the record), and is never locked across an await. A client that starts sessions in a loop writes no file (the test checks the mtimes after 200); kept results stay within Node's per-place limit of 1,000.

Compared with Node as acceptor on the same requests (same bodies, both sides; formats 2 and 3): the hello, the refusal, replays, acks, level 1 and 2 places, holds, 9 bad bodies, a body over 4 MiB, 500 frames, `bye`. Differences by design: Rust's hello lists no bots; the words of a refusal; Node's directory.

Also in `bot-link-pair`: a link sign-in no record names reaches nothing; the walk of the whole declared route list now repeats with the Companion header, a browser cookie and a ticket in the address (it grants nothing more than no ticket); work rows kept by Node survive an unlink as Node keeps them, while a record with unfinished work is refused 501 untouched; two admins, a member and a guest present at the next ask end every link like Node (file removed, 403).

Not tested: a Node dialer that restarts mid-exchange (the dialer's data directory is copied per start, so a second start is another place; a new session is covered by `fresh:true` in the differential test); a dialer over the real Companion Noise transport (the layer order and the header path are covered, a reference phone is not driven); the 25 s hold itself (holds of 1.2 s and 6 s were run, and the bound is the `wait` limit the body check enforces).

Logs: [sync-red.log](sync-red.log) (new tests against the previous binary: 1 pass, 10 fail; subtests are not counted when their parent fails), [sync-green.log](sync-green.log) (21/21), [sync-pair-green.log](sync-pair-green.log) (40/40), [sync-defect.log](sync-defect.log) (a store on every new session: 20 pass, 1 fail; reverted), [sync-regression.log](sync-regression.log) (201 tests, 199 pass, 2 fail = `paired` and its parent, 0 skipped), [sync-clippy-default.log](sync-clippy-default.log), [sync-clippy-all.log](sync-clippy-all.log), [sync-unit.log](sync-unit.log) (`--lib`; the bin test `what_waits_belongs_to_one_workspace_and_is_bounded` was run separately: 1 pass). `fuzz/fuzz_targets/bot_link_bodies.rs` also feeds `sync` and the state reader; not compiled or run.
