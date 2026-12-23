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
