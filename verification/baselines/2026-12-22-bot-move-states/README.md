# Bot move states (B3)

`POST` and `DELETE /api/bot-moves/:bot` and the stricter-than-Node `GET`, compared with pinned Node v0.1.213 on
formats 2 and 3 by `backend/rust/tests/differential/bot-move-states.test.mjs`.

- `red.log`: the test against the binary before this change (31 of 31 fail: 405 on POST and DELETE, 403 on a credential-less GET).
- `green.log`: the same test against the new binary (31 of 31 pass).
- `defect-*.log`: format 3 against binaries with one deliberate defect each; the test fails at the first
  assertion that names the rule.
  - `hidden-lost`: a bot moved to a team stays visible (`hidden` not set on `moved`): "persisted records after moved".
  - `arrive-any-hold`: `arrived` accepted for a hold that is not a return: the POST answer differs.
  - `rooms-kept`: a bot moved to a personal team keeps its rooms: "persisted records after moved to the cloud".

Not done here: `botLink`, place-to-place transfer, copying, the `botMove`/`botLink`/`move` capabilities. Rust refuses
(503, nothing written) a move that needs routines, webhooks, app events, waits, a `computer-*` team's logins or MCP
lists it cannot switch; companions are refused; a send to a moving bot is refused only on the turn-target route.

## Turns of a moving bot

Before this, only a new message was refused. `steer-gaps.test.mjs` compares the other ways a turn starts, with a second bot that may move, on format 3.

- [moving-turns-red.log](moving-turns-red.log): on the build with the move states alone, an edit ran the engine for a bot held for a move (202 where Node answers 409), and a queued chip was started at boot.
- [moving-turns-green.log](moving-turns-green.log): a hold while the bot answers is refused as busy, and a send, an edit and a queued chip of a moving or moved bot are refused with Node's words. The engine never runs. An answer to an old question card goes through the same check and was not run separately.
