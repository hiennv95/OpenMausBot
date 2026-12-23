# Bot moves that need more than the bot's own record (B3, rest)

Compared with pinned Node v0.1.213 (7e949472) on storage formats 2 and 3 by
`backend/rust/tests/differential/bot-move-rest.test.mjs` (harness: `bot-move-rest-harness.mjs`). Every server runs on a
temporary data directory with loopback only.

## What Rust runs, and what it does not

Rust has no runner for routines, webhooks, app events or waits: it reads none of `routines.json`, `webhooks.json`,
`app-triggers.json` or `waits.json` (only the move code opens them, to refuse), starts no schedule and no listener, and does
not wait on anything. A move that would have to switch one of them off, on, or cancel it therefore still answers 503 with
words and writes nothing, rather than store a switch that nothing in Rust obeys.

## 1. MCP servers on arrival and on `back`

Node, on a computer, switches off the command MCP servers a bot would use here that it did not use here before (`had`),
lists them in the arrival's `offHere.mcpServers`, and writes the bot's `mcpServers` without them. Rust refused every
arrival and `back` while `config.json` had any server.

- `move_mcp.rs` reads `config.json` as Node's `mcpServersHere` does: which entries are valid (the zod rules of
  `parseStoredMcpServer`, strings measured in code points as zod 4.6 does), on, not another computer's, not another bot's,
  and which run a command.
- `arrived` keeps the facts first, switches the servers off, then lets the bot go; asked again after a stop it goes on
  from the facts it kept (same hold), as Node does.
- [mcp-red.log](mcp-red.log): 16 of 16 fail on the build before (503 "The MCP servers this bot would use here are not known here.").
- [mcp-green.log](mcp-green.log): 16 of 16 pass, 0 skipped: about 100 config entries, arrival and `back`, a restart in the
  middle, a repeat of the same request, facts kept by a stopped arrival (same hold, another place, another hold, already
  arrived), a write that fails (directory not writable: both answer 5xx, nothing changes, the same ask then goes through),
  the frames a phone sees, and each server opening the folder the other wrote.
- Defects (each reverted):
  - [forgets what the bot used before](mcp-defect-forgets-before.log): fails at the arrival of a bot with `had`.
  - [recomputes facts it kept](mcp-defect-recomputes-kept.log): fails in "stopped half-way".
  - [`back` keeps the servers](mcp-defect-back-keeps-servers.log): fails in "persisted records after back".
  - [accepts an OAuth redirect on a port under 1024](mcp-defect-low-port.log): fails at the first arrival.
  - A server's `runsOn` is not checked: valid or not, an entry that names a computer is left out, so no output can tell.
- [mcp-regression.log](mcp-regression.log): this test, bot-move-states, bot-arrive, move-state, bot-move-size, the four
  bot-link tests, desktop-readiness and mobile-standalone-baseline: 267 tests, 265 pass, 0 skipped, 2 fail (`paired` and its suite).

## 2. Webhooks and app events that come with a bot

On a computer Node does not switch a webhook or an app event on when a bot arrives: it stays off, and the arrival's
`offHere.webhooks` and `offHere.appEvents` name (id and name) the ones the bot had on where it came from (`on`). Rust refused
an arrival whenever any automation file named the bot.

- The arrival reads `webhooks.json`, `webhooks-events.json`, `app-triggers.json` and `app-triggers-events.json` (the route
  files Node merges in) and names the rows of this bot that the request lists. Nothing is written to those files. A routine
  of this bot that the request lists still answers 503 with words: switching it on needs a routine runner Rust does not have.
- A hold now also refuses on an enabled webhook or app event that lives in a route file; before, only the main files counted.
- [hooks-red.log](hooks-red.log): 10 of 26 fail on the MCP build (503 "This bot has routines, webhooks or app events that only
  the app's server can switch on."); the 16 that pass are the MCP tests of section 1, run in the same file.
- [hooks-green.log](hooks-green.log): 26 of 26 pass, 0 skipped. Disabled ones named too, saved names kept as written, rows of
  the route files, another bot's rows and ids the request does not list left out, `call:` keys ignored, a restart in the
  middle, the same request again, each server opening the folder the other wrote.
- Defects (each reverted): [route files not read](hooks-defect-no-route-file.log), [another bot's rows named](hooks-defect-any-bot.log),
  [everything named when the request lists nothing](hooks-defect-unlisted.log): each fails at the first arrival that shows it.
- [hooks-regression.log](hooks-regression.log): the same set as section 1: 277 tests, 275 pass, 0 skipped, 2 fail (`paired` and its suite).

## 3. A bot that arrives with what it was made with

Creation under `arriving` answered 501 for any setting beyond a name and a model, for an effort or variant, and for a
conversation id that is not a UUID. It now takes the body the way Node does (`useDefaults` is forced off, `id`,
`threadId`, `requireAvailableModel` and `arriving` are read by the move, not the profile) and goes through the same settings
path as an ordinary bot.

- Settings that ordinary creation already stores now arrive too: title, description, department, standing instructions,
  colour (kept as asked; the rotation colour only fills a gap), mascot, `approvalMode` ask or full, `browser` and `composio`
  false, `mcpServers: []`, and a model chosen in `settings`.
- The named model is checked in Node's order: the schema (lengths, unknown fields, effort level, variant text, not both),
  then `requireAvailableModel`, then that the engine offers the effort (model option first, then the engine) or variants.
  An instance nobody has takes an effort without a check, as in Node. An engine whose capabilities Rust cannot describe
  answers 501 rather than a guess.
- A conversation id of letters, digits, `-` and `_` (8 to 128) is kept as it is; the append journal's recovery checked for
  a UUID and refused such a row, so a failed write could not be settled.
- Still refused in words (501, nothing written; tested on Rust alone because Node makes these bots): `approvalMode`
  auto, `browser` or `composio` true, any `mcpServers` other than `[]` (or null), a top-level `soul`, and `copied`.
  Ordinary creation cannot store them either.
- Known difference left: an invalid `mascotMaterial` answers "mascotMaterial must be fluffy, matte, metallic, or null"
  where Node says "mascotMaterial is not valid". It is ordinary creation's message, not the arrival's.
- [create-red.log](create-red.log): 8 of 36 fail on the webhooks build. [create-green.log](create-green.log): 36 of 36 pass,
  0 skipped. Defects (each reverted): [every effort offered](create-defect-effort.log) and
  [a requested colour overwritten by the rotation](create-defect-color.log): both 8 of 36 fail.
- [create-regression.log](create-regression.log): 287 tests, 283 pass, 4 fail, 0 skipped: `paired` and its suite, and
  `a bot that arrives changes for phones and the app with the same frames` (format 2) and its suite, where Node sent an extra
  `notify` frame once. The file alone passed twice afterwards ([create-arrive-rerun.log](create-arrive-rerun.log): 14 of 14).

## 4. Routines and waits: no runner, so the move stops in words

Rust has no runner for routines, webhooks, app events or waits: the only places that read `routines.json`, `webhooks.json`,
`app-triggers.json` or `waits.json` are the move code, the file-copy rules, template export and backup. Nothing fires one, so
a held bot cannot be shown to be quiet by anything Rust does, and storing "switched off" for a switch nothing obeys would
be a lie. This slice changes no code: it pins what already refuses, on a Rust-only fixture (Node would do the switching and
answer 200, so the answers cannot be compared; the files are not given to Node).

- A hold stops (503, nothing written) for an enabled routine, a webhook or app event in a route file, or any wait of the bot.
  It goes through for a disabled routine, a routine of somebody else, and a run row that names the bot.
- A move to a team that is not the person's own stops for a routine, and for a wait to any team.
- A release stops while a kept `routine:`, `webhook:` or `app-event:` key remains: only the app's server could turn it on.
- An arrival that names a routine of the bot in `on` stops; one that names none, or only another bot's, goes through.
- The four files are byte for byte what they were.
- Not compared with Node: the cases that go through (disabled, somebody else's, run rows) are pinned from Node's source
  (`bot-moves.ts`), because Node needs valid automation rows to boot on and the fixture only has the fields Rust reads.
- [refusals-green.log](refusals-green.log): 14 new tests (7 per format) pass, 50 of 50 in the file, 0 skipped. Defects (each
  reverted): [hold refusal removed](refusals-defect-hold.log) and [wait refusal removed](refusals-defect-wait.log): 4 of 50
  fail each (the matching subtest on both formats).
- [refusals-regression.log](refusals-regression.log): 301 tests, 299 pass, 2 fail (`paired` and its suite), 0 skipped. An
  earlier run of the same set ([refusals-regression-flaky-run.log](refusals-regression-flaky-run.log)) failed one more
  test: the MCP file's cross-open on format 3 (Node's launch check of the roster); the file passes alone and in the rerun.
