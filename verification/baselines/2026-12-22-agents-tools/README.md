# D3: the agents server, its routes and who may call them

Pinned Node is v0.1.213 (`7e949472`); `server/...` paths are in that tree. Rust is branch `rust/d3-agents-tools`, cut from
`rust/s01-a-clean-build` (`698ebcdb`). Everything below was run on disposable workspaces with the fake Claude CLI.

## 1. Audit

### How a call reaches a route

The engine starts the stdio `agents` server (`server/drivers/agents-proxy.ts`, answers in `agents-mcp.ts`). Each tool is
rendered by `agents-call.ts` and calls loopback `/api/internal/*` with `OMB_COMMS_TOKEN`
(`drivers/agents-client.ts:57-59`). One gate in `server/index.ts:12683-12748` runs before every route, in this order:

| # | Check | Node | Answer |
| - | ----- | ---- | ------ |
| 1 | Bearer is a live capability record. A record dies with its turn (`revokeInternalCapabilityGeneration`, 1713) or after 30 days (`INTERNAL_CAPABILITY_ORPHAN_MS`, 1621) | `index.ts:1761-1772` | 401 `unauthorized` |
| 2 | The record's bot still exists | `index.ts:12688` | 401 |
| 3 | An external-runtime token (`external-runtimes.json`) reaches only `GET agents`, `GET assignment-status`, `POST coordinate-bots` | `index.ts:1630-1632, 12691` | 403 |
| 4 | Proactive (read-and-draft) fence | `index.ts:12694` | 403 `READ_AND_DRAFT_REFUSAL` |
| 5 | A Bot API thread reaches only `GET/POST tool-result` and `POST hook` | `bot-api-fence.ts:15-27`, `index.ts:12694` | 403 `BOT_API_REFUSAL` |
| 6 | Cloud-guest and outside-driven threads reach only the `EXACT` list | `host/outside-fence.ts:12-73` | 403 `OUTSIDE_REFUSAL` |
| 7 | Bot-link held thread | `index.ts:12695` | 403 |
| 8 | The record's kind is the route's kind (`agents`, `hooks`, `data`, `phone`, ...) | `index.ts:12697-12714` | 403 `this internal capability cannot access that service` |
| 9 | `?self`, `?fromBotId`, `?botId` differ from the record's bot; `?fromThreadId` differs from its thread | `index.ts:12719-12727` | 403 `...different bot` / `...different conversation` |
| 10 | A body is read only while the turn is live, and its `fromBotId`/`botId`/`fromThreadId`/`threadId` must be the record's | `index.ts:12728-12740`, `host/internal-body-ids.ts` | 401 `TURN_ENDED_REFUSAL`, 403 |

The record also holds `depth` (a teammate's report keeps one bearer but a deeper `depth`), `createdBots` and `openedThreads`
(per-turn caps for `create-bot` and `POST threads`), `skillAuthoring`, `roomHandoffId` and the turn generation
(`index.ts:1688-1700`). The bearer is stable per bot, thread and grants; the record behind it is per turn.

### Routes behind the `agents` kind, and the tools that call them

R = reads only. W = writes state. "Personal" = a one-owner server serves it. "Rust now" is this branch before this wave
unless it says otherwise.

| Tool(s) (Node call code) | Route (Node) | Touches | Who may call | Personal | Rust now |
| ------------------------ | ------------ | ------- | ------------ | -------- | -------- |
| `list_bots` (`agents-call.ts:328`) | `GET agents` (`index.ts:12935`) | R: bots reachable from the caller (`peer-roster.ts` `reachablePeers`, `host/personal-reach.ts`, `department-wall.ts`) | any `agents` turn, external runtime too | yes | 501 -> **ported here** |
| `tool_result_read` (`agents-call.ts:245`) | `GET/POST tool-result` (`routes/internal-tool-results.ts:15-46`, `tool-results.ts`) | R/W: a per-(bot, thread) cache, 128 KiB, 1 h, 16 per owner | the owning bot and thread only; allowed to Bot API and outside threads | yes | 501 |
| `list_threads` (`agents-list-threads-tool.ts:7`) | `GET threads` (`routes/internal-threads.ts:56`) | R: own tasks plus tasks the caller opened on reachable peers; coordinator state, queue position, lent-computer view | caller's own conversation (`ownsThread`) | yes | 501 |
| `session_search`, `session_read` (`agents-call.ts:813-860`) | `GET session-search`, `GET session-read` (`routes/internal-session-history.ts:84,142`) | R: message FTS over the bot's own threads, memory files, team memory; writes a recall-disclosure line in a room | `fromBotId` must be the record's bot and own the thread; another bot's message reads as missing | yes | 501 |
| `list_models` (`agents-call.ts:469`) | `GET models` (`routes/internal-models.ts`) | R: engine registry and model options | any `agents` turn | yes | 501 |
| `usage_limits` (`agents-usage-tool.ts:3`) | `GET engine-limits` (`routes/engine-limits.ts`) | R: engine usage windows | any | yes | 501 |
| `what_changed` (`agents-what-changed-tool.ts:8`) | `what-changed` (`routes/what-changed.ts`) | R: the bot's own folders | any | yes | 501 |
| `skills_list` (`agents-skill-tools.ts:11`) | `GET skills` (`index.ts:13187`) | R | any | yes | 501 |
| `list_rooms`, `list_room_targets` (`agents-call.ts:346,256`) | `GET rooms`, `GET room-targets` (`index.ts:13023,13492`) | R: rooms the bot is in | any | yes | 501 |
| `assignment_status` (`agents-call.ts:299`) | `GET assignment-status` (`index.ts:13423`) | R: coordinator hand-offs | any; external runtime too | yes | 501 |
| `list_team_setup`, `list_team_library` (`agents-call.ts:475,478`) | `team-setup-catalog`, `team-library` | R | Chief of Staff | yes | 501 |
| `trigger_info`, `list_waits` (`agents-call-triggers.ts:14`, `agents-wait-tools.ts:6`) | `GET triggers`, `trigger-events`, `waits` | R: routines, waits | any | yes | 501 |
| `coordinate_bots`, `post_to_thread`, `post_to_room`, `start_thread`, `retry_thread`, `swarm`, `check_back`, `wait_until`, `cancel_wait`, `automation_event` | `POST coordinate-bots`, `post-to-thread`, `post-to-room`, `threads`, `retry-thread`, `bursts`, `check-backs`, `waits` ... | W: start turns, delegate to another bot, post messages, schedule | caller's own conversation, `depth`, `openedThreads` cap, personal-reach rules, outside/guest fence | yes | 501, **not this wave** |
| `create_bot`, `propose_team_setup`, `propose_bot_deletion`, `propose_profile`, `propose_model`, `propose_team_memory`, `memory_update`, `memory_log`, `mcp_server`, `app_settings`, `skill_manage`, `manage_room`, `rename_thread`, `set_main_thread`, `close_thread`, `chat_folders`, `trigger`, `delete_trigger`, `board_*`, `room_plan`, `react`, `share`, `message_person`, `report_bug` | the matching `POST` routes | W: bot, profile, memory, settings, MCP servers, skills, rooms, triggers | per route; most also ask a person's card first | most yes; `team-memory`, `people/message`, `board` need a team | 501, **not this wave** |
| `request_credential`, `request_sign_in`, `fill_login`, `create_options_card`, `show_widget`, `show_html`, `show_draft`, `pin_widget`, `publish_page`, `attach_file`, `send_voice_note`, `generate_*`, `edit_image`, `publish_app`, `check_app_hosting` | cards, vault, media, hosting routes | W: cards, vault reads, files, network | per route | partly | 501, **not this wave** |
| `vm_exec`, `select_computer`, `reset_cloud_computer`, `list_shared_computers`, `shared_computer`, `ask_for_computer` | `vm-exec`, `computer/select`, `cloud-computer/reset`, `shared-computers`, `computer-asks` | W: a computer | needs a local VM, a cloud home or lending | no without those | 501 |
| `join_meeting` ... `post_meeting_notes`, `research_*`, `x_search`, `decide`, `extract`, `generate_speech` | `meetings/*`, `helpers/*`, research | W/network | per route | needs credentials | 501 |
| `list_unread_notifications`, `mark_notifications_read` (MausBot only) | `GET/POST notifications` | R/W | the person's MausBot | yes | 501 |

Other kinds have their own routes and are outside this wave: `hooks` (`POST hook`, Rust serves it), `data` (`POST data/mcp`,
Rust serves it on the `data` build), `phone`, `device`, `browser`, `computer`, `email`, `connectors`, `lent`.

### What the stdio listing does and does not say

`tools/list` is the same catalog for Node and Rust (`agents.rs` already ports the profile, the switches and the schema
transforms). A tool Rust cannot run is still listed, because the listing is the model-facing contract that
`engine-invocation` compares byte for byte; a call to it answers an `isError` result that says it was not ported. The
tools this wave runs are in section 3.

## 2. Slice 2 and 3: `GET /api/internal/agents` and `list_bots`

What changed (Rust): `src/harness_mcp/roster.rs` (the peer rule, a port of `peer-roster.ts` `reachablePeers` and
`department-wall.ts` for a server with no team rules), `routes.rs` (the route, plus the Bot API thread fence of
`bot-api-fence.ts:15-27`), `src/workspace/harness_roster.rs` (reads the bots snapshot, `section-contexts.json` through
`json_input`, and a thread's Bot API flag), `agents_call.rs` (the `list_bots` stdio tool, `agents-call.ts:328`, with the
24000/16000 unit bound of `capResult`), and `main.rs` (mounts the source when a workspace lease exists).

Authority the route keeps from Node's gate: a forged, ended-turn or wrong-kind bearer (a hooks token gets 403), `?self`,
`?botId`, `?fromBotId` of another bot and `?fromThreadId` of another conversation (403), a Bot API thread (403
`BOT_API_REFUSAL`), the asker never listed, hidden bots never listed, and the department wall (`reach` open, chiefs, closed;
the `coordinator` rule) decided from the bot facts, not only the scope. Output order is the asker's department first, then
by department name in UTF-16 order, stable.

Refused rather than guessed: a roster with team-only facts (`visibility`, `createdBy`, `reportsTo`, a default bot's
`person`) answers 501 naming the fact; an unreadable roster or `section-contexts.json` answers 503; a build or test with no
roster source keeps the old 501.

Tests: `tests/differential/agents-tools.test.mjs` (4 tests against pinned Node: roster plus the auth matrix, closed, chiefs
and coordinator rules, ended turn, and the stdio `list_bots` tool through Node's `agents-proxy.ts` against `omb-backend mcp
agents`), `tests/agents_roster.rs` (6 tests), and unit tests in `roster.rs` and `agents_call.rs`.

| Run | Command result |
| --- | -------------- |
| Red: baseline binary (HEAD, no change) | `logs/red-agents-tools.log`: 4 tests, 0 pass, 4 fail (501 where Node answers 200) |
| Green: this branch | `logs/green-agents-tools.log`: 4 tests, 4 pass, 0 fail, 0 skipped |
| Defect: the hidden-bot filter removed | `logs/defect-hidden-bots.log`: 3 of 4 fail; the file was restored and the build repeated |
| `cargo test --release --test harness_mcp` (through `with-upstream.mjs`) | 3 pass; `logs/cargo-test-harness.log` |
| `cargo test --release --test agents_roster`, `--lib harness_mcp` | 6 pass, 13 pass |
| `cargo fmt --check`; clippy `-D warnings`, default and `--all-features`, all targets | clean; `logs/fmt.log`, `logs/clippy-*.log` |
| `desktop-readiness` + `hosted-independence` | 13 tests, 13 pass, 0 skipped |
| `conversation-writes` | 111 tests, 106 pass, 0 fail, 3 skipped (the fixture's own `skip`s: 12 MiB RSS probe, two bot-creation cases), 2 todo (marked in the file; the deletion case with dispatch is one) |
| `verification/engine-invocation.mjs` | exit 0, `missingInRust` and `extraInRust` empty; `logs/related-engine-invocation.log` |

All `OMB_RUST_*_BIN` variables pointed at this branch's own default release build, and `OMB_RUST_CONTRACT_BIN` at its
`contract-fixture` build. No test was skipped in the new files.

Not the same as Node: the full tool catalog stays listed (the listing is compared byte for byte by engine-invocation), so a
tool that is not ported is listed and refuses when called; results over 24000 units are cut to the 16000-unit preview with
the "could not be saved" notice because Rust has no `tool-result` store; no `tool-timing` receipt is posted;
external-runtime tokens, the proactive fence and the outside/guest fence are not ported (so those callers get 401 or are
not fenced, where Node answers); held secrets are not scrubbed from the text; `redact_credentials` is assumed equal to
Node's `redactSecretsInText` for large outputs and was not compared.

Left for later (read-only, each needs data Rust does not yet own): `list_threads` (queue position, coordinator state),
`session_search` and `session_read` (message full-text search, memory files), `tool_result_read` (the result cache),
`list_models`, `usage_limits`, `what_changed`, `skills_list`, `list_rooms`, `assignment_status`, `trigger_info`.

## 3. Slice 4: Bot API

Node: `bot-api.ts` (`BOT_API_RATE_LIMIT` 10 per minute at 15, `BOT_API_MAX_PENDING` 50 at 18,
`BOT_API_MAX_MESSAGE_CHARS` 20000 at 19, key prefix `bak_` at 23, `authorize` 299, `admit` 308, attempts 49-69). On Rust the
key lifecycle for a personal server (enable, new key, disable, acts-as-owner) is already ported and differentially tested
(`verification/baselines/2026-12-20-bot-api*`). What is not ported is the public ingress that uses a key: key check, the
rate window, the pending cap, the message cap, the attempts log and the confinement of the turn. Adding the limiter
without that ingress would be dead code, so no change is made in this slice; the fence this wave ported (a Bot API thread
reaches only tool-result and hook) is the part of Bot API authority that the internal routes need.

## 4. Proposed wording

Registry row "Agents server mounted, but every agents tool call is refused as not ported": status Partial. `GET
/api/internal/agents` and the `list_bots` tool match pinned Node on a personal server (hidden bots, self, department wall,
coordinator rule, Bot API fence, forged, ended and wrong-kind tokens); a roster with team-only facts answers 501; every other
agents tool still answers an explicit not-ported error. Evidence `verification/baselines/2026-12-22-agents-tools/`.

## 5. Wave 2, slice 1: `tool-result` and `tool_result_read`

Node: `tool-results.ts` (store, limits), `routes/internal-tool-results.ts:15-46` (routes), `drivers/agents-result.ts:17-33`
(`boundedAgentResult`), `drivers/agents-call.ts:144,245-254` (`capResult`, `tool_result_read`),
`drivers/agents-schema.ts` (`outOfBounds`), `bot-api-fence.ts` (the route list).

Rust: `src/harness_mcp/tool_results.rs` (the store: one per backend process, as Node's is one per server), the two routes in
`routes.rs`, `agents_call.rs` (`tool_result_read`, and `list_bots` and every error now saved through the route when over
24000 units), and `bounds.rs` (the schema bounds check every ported call is held to before it runs; `offset: -1` reads
"tool_result_read was not run: offset must be at least 0 (it is -1)" on both).

Authority and limits, each compared with pinned Node by `tests/differential/agents-tools.test.mjs`:
- A result belongs to the bot and conversation that saved it. Another bot's turn gets 404, the same answer as for an id
  that never existed; a forged, missing, hooks-kind or ended-turn bearer gets 401 or 403 before any id is looked at; a
  body or query naming another bot or conversation gets 403.
- Ids are `r-` plus a v4 UUID and are read only in that shape (400 otherwise). Offsets are read as JavaScript `Number`
  would (`1e3`, `0x10`, ` 7 `, `""`, `+5` accepted; `-1`, `1.5`, `abc`, 2^53 refused), counted in UTF-16 units, and one that
  points at a pair's second half starts at the pair.
- Save: text 1 to 131072 units (else 400), `truncated` a boolean when present. The text is redacted before it is cut. 16
  results and 2 MiB per owner, 128 results and 16 MiB in all, the oldest going first; one hour. Pages are 16000 units.
- A Bot API conversation may use exactly these two routes and the hook route. `tests/fixtures/bot-api-fence.json` is
  Node's own `botApiRouteRefused` over 7 methods and 11 paths; the differential test asserts Node's module still gives
  that table, and `tests/agents_roster.rs` asserts the Rust gate refuses exactly the same rows.

Redaction: `redact_credentials` against Node's `redactSecretsInText` through the route, on a table of 26 secret shapes (a
provider key, a token assignment, bearer and basic headers, a URL password, a JWT, closed and unclosed private key blocks,
a short text, an emoji value, prose that must stay) and on a text whose redaction grows past the limit and is cut: all
equal.

Not compared with Node, covered by Rust unit tests only: the one-hour expiry (`tool_results.rs`, with a fake clock) and
that a result is kept across turns of one conversation (the fake CLI keeps one process per conversation, so a second turn
cannot be captured). A bot sharing a conversation with another bot (a room) is the one case where the owning bot and
the owning conversation differ; the defect that dropped only the bot check was not caught by the differential, only by the
unit test, and no room fixture exists here yet.

Differences: a lone surrogate in a saved text is a 400 here (the JSON reader refuses it) and is kept by Node; no timing
receipt is sent; a Bot API thread whose key acts as the owner is still fenced here, where Node lets it through
(`bot-api.ts` `actsAsOwner`, `index.ts` `botApiThread`), which is stricter, never looser. A Bot API turn cannot be run by
either side with the fake CLI (Node refuses to start one because its engine cannot be confined; Rust dispatch answers
503), so the fence is compared as a table and not through a live turn.

| Run | Result |
| --- | ------ |
| Red: build of the branch base (`logs/red2-tool-results.log`) | 10 tests, 6 pass, 4 fail (the four new tool-result tests; routes answer 501) |
| Green (`logs/green2-tool-results.log`) | 10 tests, 10 pass, 0 skipped |
| Defect: result read by id alone (`logs/defect2-other-bot-reads.log`) | the paging test fails; reverted and rebuilt |
| `cargo test --release` lib, `harness_mcp`, `agents_roster` (`logs/cargo-test-2.log`) | 229 + 3 + 7 pass |
| fmt; clippy `-D warnings`, default and `--all-features` | clean (`logs/clippy-*-2.log`) |
| agents-tools + desktop-readiness + hosted-independence | 23 tests, 23 pass, 0 skipped (`logs/related2-quick.log`) |
| `verification/engine-invocation.mjs` | exit 0 (`logs/related2-engine-invocation.log`) |

## 6. Notes made before slice 2 (kept)


Stopped at the end of slice 1. What the next slice needs, found by reading `routes/internal-session-history.ts` and what it
calls:

- `workspace/history/search.rs` cannot be reused: it is the person's `/api/search`, a substring scan
  (`omb_search_lower(text) LIKE ?`, newest first). The agent's search is `recallMessages` (`message-db.ts:824`): an FTS5
  `MATCH` on `messages_fts` with `bm25` ranking, `snippet()` of 48 tokens, kinds `text` and `digest`, a query built by
  `ftsQuery` (stop words dropped, every token quoted, CJK runs split at the same boundaries as the index). Rust writes
  `messages_fts` (`first_bot_messages.sql`, `history.rs` `search_text`) but never reads it. `session_read` is a plain row
  read (`readMessageText`, `message-db.ts:780`).
- Its own threads are the bot's main thread, its tasks and the rooms it is in that feed it (`recall.ts`
  `recallThreadIds`, `index.ts:1157` `recallThreads`), less threads the proactive fence confines and Bot API threads. On a
  personal server `roomFeedsBot` is true for every room unless a room has an audience floor, which Rust must refuse as
  unsupported the way the roster does.
- A call made inside a room that hits the bot's private conversations appends a disclosure line to the room
  (`discloseRecall`, `recall-disclosure.ts`). Rust cannot write that line yet, so such a call must be refused, not answered.
- `scope` `all` (the default), `memory` and `team` also search memory files (`workspace.ts` `searchMemoryFiles`) and team
  memory; `scope: "threads"` is `reachThreads` (`thread-notes.ts`). Node has no wording for "this source is unavailable", so
  those scopes stay refused with an explicit error; `conversations`, and `all` for a bot whose memory is off, are servable.
- `since`/`until` read `today`, `yesterday` and bare dates in the server's local zone (`recent-work.ts:133-162`), and the
  rendered `[date · ...]` is local time; both need the host zone (`jiff` is already a dependency).
- Output limit: `session_read` cuts text at 8000 units and appends `…`; `session_search` takes at most 25 hits (default 12).

`list_rooms` was not read.

## 7. Wave 2, slice 2: `session_search` and `session_read`

Correction to section 6: `workspace/history/search.rs` is the UI `/api/search` (a `LIKE` scan), not the recall query, so it
is not reused. Rust now runs Node's own FTS5 query (`message-db.ts:824-866`, `780`) on `messages_fts` through
`workspace/harness_history.rs`, and the routes and tool text live in `harness_mcp/session.rs` and `agents_call.rs`.

| Piece | Node | Rust |
|---|---|---|
| `GET session-search`, `GET session-read` | `routes/internal-session-history.ts` | `harness_mcp/routes.rs` `session_history` |
| sender and conversation check (`unknown sender`, `source conversation does not belong to sender`) | `resolveSender` | `HistorySource::scope` |
| own threads: main, tasks, member rooms, less Bot API threads (`index.ts:1016`, `1157-1160`) | `recallThreads` | `scope`; also excludes tasks with `routineRunId` (Rust has no routines) |
| `ftsQuery`, stop words, CJK boundary | `message-db.ts:742-760` | `session::fts_query` |
| `bm25`, `snippet(...,48)`, digests last, `since`/`until` on `m.at` | `recallMessages` | `HistorySource::recall` |
| `session_read` alias, blank arguments dropped | `agents-call.ts` `resolve`, `dropBlankArguments` | `agents_call::session_arguments` |
| tool text, `recallWhen` in the host zone, 8000-unit read cut | `agents-call.ts:800-870` | `agents_call::session`, `read_message` |

Refused with "not ported to the Rust backend" (never answered short): `scope` `threads`, `memory`, `team`; `scope` `all`
(the default) for a bot whose memory is on, because memory-file and team-memory hits are not held; a `since`/`until`
that contains a digit and is none of span, today, yesterday, `YYYY-MM-DD`, a millisecond time or an ISO date-time
(Node falls back to `Date.parse`); a room whose `audienceFloor` is set or whose member has a `visibility` other than
everyone; any hit or read that Node would disclose to a room (a call made inside a room that reads a private thread),
because the disclosure line is a write. A digit-free `since` answers Node's 400, as `Date.parse` is `NaN` there.

Differences kept on purpose: a `q` with a NUL answers 400 "q cannot contain a NUL character" (Node passes it to SQLite and
answers its raw "unterminated string"); a missing or damaged FTS index answers 503 with a plain sentence; the Rust
main-thread task title is `Main` where Node has retitled it, so route bodies compare without `task` for the main thread.

Tests (`tests/differential/agents-tools.test.mjs`, now 14): a 40-call table of `session_search` (operators, quotes, `*`,
parentheses, `NEAR`, a 7200-character query, CJK and kana, limits, ranges, archived, deleted, Bot API and other-bot
content, a room) and `session_read` plus the route (forged, hooks, ended and no token, another bot's thread) are equal
to pinned Node over a Node-written history; rows Rust wrote through its own routes are found by Node's `recallMessages`
on a copy of the same `messages.db` with the same hits as Rust's route, and Node's FTS `integrity-check` passes on it.
Not tested: digest rows, rows after an edit/delete/branch (those writers belong to the history work), a damaged index.

| Run | Result |
|---|---|
| `logs/red3-session.log` (build of the branch base) | 14 tests, 10 pass, 4 fail (the four new ones) |
| `logs/green3-session.log` | 14 pass, 0 fail, 0 skipped |
| `logs/defect3-bot-api-thread-read.log` (Bot API tasks left in the thread list) | caught: `recent`; reverted |
| `logs/cargo-test-3.log` (`--lib`, `harness_mcp`, `agents_roster`) | 233 + 3 + 7 pass, 4 ignored |
| `logs/related3-quick.log` (agents-tools, desktop-readiness, hosted-independence) | 27 pass, 0 skipped |
| `logs/related3-conversation-writes.log` | 111 tests, 106 pass, 0 fail, 3 skipped, 2 todo |
| `logs/related3-engine-invocation.log` | exit 0 |
| `cargo fmt --check`; clippy `-D warnings --all-targets`, default and `--all-features` | clean (`logs/clippy-*-3.log`) |

## 8. Wave 2, last slice: recall gaps and `list_rooms`

### Recall gaps
- Missing or damaged index: `session-search` with a query answers 503 "The message search index is missing or damaged…"
  (route and tool text), never an empty list. A listing with no query (`since` only) does not use the index and answers.
  Test damages the FTS shadow table, then drops the index, on a live Rust workspace. Defect (errors turned into an empty
  list) caught: `logs/defect4-empty-list-on-damage.log`.
- Rows Rust writes stay in step with `messages_fts`: after a first send, an edit, an `active-branch` switch, the delete of
  another bot (its rows) and a later turn, Node's `recallMessages` on a copy of the DB, Rust's route and a direct scan of
  `messages` give the same ids for ten words (ASCII, CJK and kana), and FTS `integrity-check` passes. No Rust writer
  left the index different from Node's.
- Not covered: digest rows (Rust appends one only after tool use; the fake CLI turn makes none here), a task delete
  (Rust has no `DELETE /api/bots/{id}/tasks/{thread}`; 405), rows after a bot-API turn.
- Two time-dependent calls of the slice 2 table (`recent`, `recentNone`) were bounded with `until: 2026-06-30`; they
  compared live-turn rows written a minute apart.

### `list_rooms` (`index.ts:13023-13047`, `agents-call.ts:346-368`, `room-access.ts`)
| Who sees which room | Rule (Node) | Rust |
|---|---|---|
| sender and conversation | `connectorThread`, else 403 | same helper as recall (`sender`) |
| membership | `group.memberIds` includes the bot | same |
| one-to-one channels | skipped (`group.dm`) | same |
| unfinished setup | listed under "cannot post into" with a reason; `roomSetupPending`: a marker key exists, neither set, no message in the room | same; the message check reads `messages` |
| Team Cloud private chat | `privateTo` | not applicable to a personal server |
| audience floor, member visibility, hidden members | not consulted; member names include every member that exists | same |
| archived rooms | no such state on a room | none |
| Bot API fence | not on the allow list | not on it either: table extended with `session-read` and `rooms` (`bot-api-fence.json`) |
| forged, hooks, ended, no token, other sender | gate | compared equal |
| 50 rooms at most | `slice(0, 50)` | same |
| "rooms on another place" note | `places-elsewhere.json` | refused in words when the file exists |

`list_room_targets` was not ported: it needs `roomHandoffProblem`, department rules and `personalReach`, which Rust does
not hold. It stays refused as not ported. Gap found, not fixed: `list_bots` also appends the same `places-elsewhere.json`
note in Node; Rust's `list_bots` ignores that file (wave 1) and so omits the line when the file exists.

Differences: a wrong method on `/api/internal/rooms` answers Rust's generic 501 where Node's router answers 404.

