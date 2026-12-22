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

Not advertised: the type's promise of a bot "made held from a place" (`arriving`) is not served, and neither is
`move`. Advertising `botMove` alone would offer the phone a move it cannot finish.

## 3. What is missing, in order

1. `POST /api/bots` with `arriving` (a bot made held, hidden and taking no turn), then `botMove: 1` can be advertised.
2. `move`: `cloud-send` comparison, chats by row, manifest, changes and the arrival of lines stamped as the owner's (`move: 1`).
3. `botLink`: local state files and routes first (`bot-link.json`, `pair`, the switch, grants), then `sync`, `bots` and `file`
   between two loopback processes, then hand-offs.
4. Advertise `botLink: 3`, `botMove: 1` and `move: 1` together; `paired` goes green then and not before.

Browser-cookie sessions of the admin scope also pass the new gate for `GET`; for writes they must come from the page's own
origin, as Node needs. No test drives a cookie session here.

No parser of outside input was added: the bodies still go through `move_body::read`. No fuzz target was needed.

## Who owns the place, for a phone

In review, the first version let an admin phone read a bot's size where other people sign in. Node counts an admin phone as the owner only where one person signs in (`own-home.ts` `oneOwner`: no members, at most one admin named by address). The same missing check covered the place states. Rust now applies that rule to both. Desktop requests are unchanged.

`owner-red.log`: before the fix, 3 of 4 sign-in lists fail (members, two admins, a whole domain), each at the size route, which the test asks first. `owner-green.log`: after it, `bot-link`, `bot-move-states`, `move-state`, `bot-move-size` and `desktop-readiness` pass, 99 of 99, 0 skipped. Lists were set in `config.json`; the environment variables that override them were not compared.
