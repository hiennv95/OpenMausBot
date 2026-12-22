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
