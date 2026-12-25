# D3: the Bot API door and the authority of `/api/internal/*`

> Later code for this item is in [2026-12-26-d3-e3-e4-code](../2026-12-26-d3-e3-e4-code/README.md): written, not compared with Node. Where the
> lists below call something not ported, that page is newer.

Pinned Node is v0.1.213 (`7e949472`). Everything ran on disposable workspaces with the fake Claude CLI, one Node and one
Rust server on identical copies, Rust built `--release`.

## 1. The Bot API door (`/hooks/api/bots/<id>/messages`)

Rust: `backend/rust/src/bot_api_door.rs` (pure rules, fuzz target `bot_api_call`) and
`backend/rust/src/workspace/bot_api_door.rs` (the door on the webhook receiver, which already listens only on loopback).
Node: `server/bot-api-host.ts`, `server/bot-api.ts`, `server/webhook-ingress.ts`.

Compared with `tests/differential/bot-api-door.test.mjs` (6 tests, all pass):

- off, wrong, missing, rotated and revoked keys; a key rotated or revoked at once, also for a request already open
  (Rust looks the key up again after the body is read; Node does not, see 3);
- method, path, content type, body limit (7,121,580 bytes), malformed JSON, about 60 body shapes with zod's first issue
  word for word (code-point length, `image.mime`, unrecognized keys);
- the minute (10 calls), a new key starting it again, 429 text, refused-burst rows (`repeats`), the 200-row cap,
  `bot-api.json` re-read through Node's own `BotApiManager`, constant-time key check (`subtle`);
- GET reads: the latest reply, attachments, a pending card, answered cards, owner and platform threads;
- the owner mark (`actsAsOwner`), withdrawn mark, a frozen server (409), an unreadable `bot-api.json` (403, file untouched),
  a tenant's bot (403, platform route 401 / 501).

A call that passes every check answers **501** in Rust, records nothing and still counts toward the minute. Node answers
200, 202 or 502 there. What Rust would need: start the bot's turn with `automationSource: "api"`, `unattended`, on an engine
that can confine (`canStart`), then `createTask`/`patchTask`/`appendMessage(via: "api")` for the thread and `record`.

### Differences kept (not normalized away)

| Case | Node | Rust |
| ---- | ---- | ---- |
| JSON `1e999`, a lone surrogate `\ud800` | read as `Infinity` (zod 400) or accepted | 400 "The body isn't valid JSON" (`json_input` refuses them) |
| a stored attachment in a GET | 200 with bytes | 501 (not served; a missing one is 404 as in Node) |
| settings view `canTakeCalls`, `mayActAsOwner`, `url` | engine-based, receiver URL | `false`, `false`, app host |
| rotation during a body read | Node does not check again | Rust does |
| preview or reason cut inside a surrogate pair | recorded with a half pair | the call is not recorded |
| maintenance claim, tenant platform door | handled | not ported (501) |

## 2. Authority of the internal routes

`tests/differential/internal-authority.test.mjs` (1 test, passes). It reads every `/api/internal/*` path the pinned
`server/index.ts` names (39 paths, GET and POST each: 78 pairs per caller) and calls each as: the bot's agents token, no token, a forged token,
the hooks-kind token, and both tokens after the turn ended; plus `?self`, `?fromBotId`, `?fromThreadId` of another bot or
conversation on four routes, and a body naming another bot or conversation on three.

Result: 428 rows equal Node; 39 agent-token rows and 1 hooks-token row are 501 where Node's route would answer (the route is not ported); no gate answer
(401, 403 at the gate) differs, and no caller Node lets through is refused at Rust's gate.

One change in `harness_mcp/routes.rs`: a POST to a route Rust does not serve now applies the body-identity rule (and the
turn-ended 401) before answering 501, so a body naming another bot or conversation is 403 as in Node, not 501.

Not ported and so 501, reading tools first: `GET threads`, `GET room-targets`, `GET shared-computers`, `GET models`,
`GET engine-limits`; writing tools: `POST threads`, `post-to-thread`, `post-to-room`, `create-bot`, `create-room`,
`manage-room`, `retry-thread`, `team-memory`, `trigger-requests`, `options-card`, `voice-note`, `fill-login`, `vm-exec`,
`computer/select`. Their per-route refusals (a Chief of Staff, a switch that is off) are Node's own and are not compared.

## 3. Not done

- Internal reading and writing tools above (each needs its own Node-side fixtures).
- Hooks, MCP and ACP contract tests beyond the gate; the MCP data difference was not explained with fixtures.
- Tool scope and token life beyond "the turn ended" and the 30-day orphan.
- clippy `--all-features` and `--no-default-features`; `task-writes` (needs the contract-fixture binary), desktop-readiness, hosted-independence, the full suites: not run.
