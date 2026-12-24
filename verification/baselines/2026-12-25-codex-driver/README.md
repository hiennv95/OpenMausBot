# Codex driver (task A2): inventory of pinned Node, and what the Rust driver covers

Source: pinned Node `7e949472` (v0.1.213), `server/drivers/codex.ts` (1552 lines) and the helpers it imports.
"This piece" is `backend/rust/src/codex/`, a standalone module that nothing in the running backend calls yet.
"Left" is not ported: Rust either refuses the input whole with a clear error or ignores it, as the last column says.

## 1. What Node starts, and with what

| Item | Node | Piece |
| --- | --- | --- |
| Program | `config.cli` (default `codex`), `app-server` first, then `-c` overrides typed into the CLI setting (`codexLaunch`) | this piece, except a CLI setting with arguments: refused |
| Provider args | `-c model_provider="<p>"` from the model id (`codexSelectedProviderArgs`); local-provider args (`codexLocalProviderArgs`) when the model names one | official models and `provider::model` ids this piece; local providers that need `config.toml` reads: left, refused |
| Tool surface | `features.browser_use`, `browser_use_external`, `computer_use`, `plugins`, `apps` = false, `plugins={…}` table, `tools.update_plan.enabled=true` | this piece |
| Guest / link | `features.shell_tool`, `unified_exec`, `view_image` = false, `web_search="disabled"` (`shellOff`) | left, refused |
| Engine image tool | `features.image_generation=false` when `noEngineImages` | this piece |
| Native skill denials | `skills.config=[…]` from the bot's denials | left (turn takes no bot id) |
| Shell snapshot | `features.shell_snapshot=false` with a tool scope, mounted private env or a plan token bridge | left with MCP mounts |
| Environment | process env, then the instance's environment, `PATH` = augmented path, `NPM_CONFIG_LOGLEVEL=error`; `OPENAI_API_KEY` (any casing), workspace credentials and control-plane `OMB_CLOUD_*` removed; `OPENMAUSBOT_CHATGPT_TOKEN`, `OPENMAUSBOT_CODEX_API_KEY`, plan bridge names removed; `OMB_ENGINE_TAG` | this piece |
| Codex home | `keepChatsOutOfCodexHistory`: with a login file in `CODEX_HOME`, a linked home inside the data folder | left: a `CODEX_HOME` holding `auth.json` is refused |
| Sign-in modes | own login, ChatGPT plan (token bridge), Company billing (`managed`), direct API (`endpoint`), device-auth home | own login only; the others are refused |
| Process | own process group, stdio piped, `cwd` = turn cwd or home; launch slots (`OMB_CODEX_LAUNCH_SLOTS`, waiting notice) | this piece, slots: left |
| Bot box / Team Cloud home | `engineHomes.forSpawn`, `botBox.wrap` | left (caller hands over the final environment) |
| Warm reuse | keeps the process and thread after an ok turn (`OMB_CODEX_SESSION_KEEP`) | left; the differential runs Node with `OMB_CODEX_SESSION_KEEP=0` |
| Stop | `turn/interrupt` first, 750 ms grace (`FAKE_CODEX_INTERRUPT_GRACE_MS`), then SIGTERM to the group, SIGKILL after 5 s | this piece |

## 2. JSON-RPC the driver sends

| Method | When | Piece |
| --- | --- | --- |
| `initialize` `{clientInfo:{name:"openmausbot",title:"OpenMausBot",version},capabilities:{experimentalApi:true}}` then `initialized` notification | every launch | yes |
| `config/read` `{cwd,includeLayers:false}` | every launch; `invalid configuration` and other errors get fixed messages | yes (the result is checked for the fields the piece uses) |
| `thread/start` | no resume cursor | yes: developerInstructions, cwd, model, modelProvider, approval params, `ephemeral`; `environments: []` for a shell-off turn: left |
| `thread/resume` | resume cursor; archived thread: `thread/unarchive` then resume again | yes |
| `thread/inject_items` | instructions changed since the thread's receipt | yes, whole-block replacements only; a receipt from a split-prompt turn (sections, roster, openings) is refused |
| `turn/start` | every turn; the same again with the legacy approval fields when a profile is refused | yes; images, `additionalContext` (skills of an ephemeral split prompt): left |
| `turn/steer` | steering a running turn | yes |
| `turn/interrupt` | Stop | yes |
| `thread/compact/start` | compaction (`codex-compact.ts`) | left |
| `model/list`, `account/read`, `account/rateLimits/read` | catalog, identity, usage meter | Rust has `engine/codex_catalog.rs`; the others: left |
| `login status` (CLI, not RPC) | before a ChatGPT-login turn | yes, with no login file only |
| `codex exec` | background text (titles, memory) | left |

## 3. What the app-server sends the driver

Notifications: `mcpServer/startupStatus/updated` (left: no mounts), `error` (both shapes, `willRetry`), `guardianWarning`, `item/autoApprovalReview/completed`, `item/agentMessage/delta`, `item/reasoning/textDelta`, `item/reasoning/summaryTextDelta`, `item/fileChange/patchUpdated` (left: no `turn.progress`), `item/commandExecution/outputDelta`, `item/started`, `item/completed` (agentMessage incl. async questions, imageGeneration, commandExecution, fileChange, mcpToolCall, webSearch, reasoning, contextCompaction), `thread/tokenUsage/updated`, `turn/plan/updated`, `turn/completed`, `modelProvider/authRecoveryStarted|Completed`; all others are ignored as Node does. All in this piece except `mcpServer/startupStatus/updated`, MCP images in tool results, and `item/*` of mounted MCP servers beyond the plain tool event.

Server requests: `execCommandApproval`, `applyPatchApproval`, `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `mcpServer/elicitation/request` (tool-call permission, app-access form), `item/tool/requestUserInput`: in this piece. `mcpServer/elicitation/request` that is a form: Node opens a form card; Rust answers `{action:"decline"}` (left). Any other method: error `-32601 "Unsupported server request: <method>"`.

## 4. Events the driver emits

`turn.started`, `session.started`, `runtime.notice`, `runtime.error` (with `setup`, `limit`, `limitResetsAt`), `turn.retrying`, `turn.completed` (`ok`, `stopReason`, `cost`, `usage`, `unsent`, `invalidatedSessionId`), `content.delta` (assistant_text, reasoning_text), `item.started`/`item.completed` (tool, assistant_text, assistant_image), `item.updated` (reasoning), `item.output`, `turn.progress` (patch), `context.compacted`, `thread.token-usage.updated`, `request.opened`, `request.resolved`. All in this piece. Not emitted: the notices of mounted MCP servers, `unsupported call` rollout notices, `team tools failed`.

## 5. Retries and recovery

Transient launch failure before `turn/start` is acknowledged: up to 3 launches, backoff 1 s / 3 s / 8 s with ±25 % jitter (`FAKE_CODEX_RETRY_SCALE`), `turn.retrying`: this piece. Login race retry and plan-model hiding: left (need a login file). Session rebuild from `recoveryText` after a missing, archived, busy or mismatched thread, dropped sessions, instruction overflow reset: left (a failed resume is reported as the error Codex gave).

## 6. What the Rust driver does now, and how it is proved

`backend/rust/src/codex/` is a standalone module (`omb_backend::codex`, Unix only); nothing in the running server calls it yet. `backend/rust/examples/codex_driver.rs` plays a scenario through it, and `backend/rust/tests/differential/codex-driver.test.mjs` plays each scenario through pinned Node's `CodexDriver` (`codex-driver-node.mjs`) and through the Rust driver, against the same fake app-server (`server/testing/fake-codex-app-server.ts`, run in an isolated `HOME`, `CODEX_HOME` and data folder).

Compared per scenario, after replacing run-specific values (turn and request ids, times, the temp folder, process ids in native thread ids, retry jitter inside ±25 %):

- the argv and the whole environment the app-server was started with (`PATH` is the value the server hands the driver; the test feeds Rust the one Node computed);
- every JSON-RPC request the fake received from the process that got `turn/start`, in order, with params, and the client's reply to the app-server's last request (`decision`);
- every event emitted, in order, with all fields;
- the answers `respond`, `steer` and `interrupt` returned;
- the instruction receipts left in the data folder (as parsed JSON, key order ignored).

40 scenarios, all equal: happy, stream, resume, archived resume, approval allow and deny (legacy and current methods), full access, unauthorized, usage limit, legacy error, logged out, early tool error, transient launch crash (retry, kill, silent exit, exhausted), SIGKILL on `turn/start`, provider safety block (reply, completion, notification), sign-in refused, missing bearer, config read error, invalid encrypted content, start error, question (answer, denied), multi-question, mixed, empty and malformed questions, async question, permissions approval, late request, interrupt, interrupt ignored, steer, steer unanswered. `scenarios/` holds what both produced for each (scrubbed), `differential-run.txt` the run, `red-first.txt` the comparisons failing when the Rust side is changed on purpose.

Rust unit tests: `cargo test --lib codex::` (12). Fuzz target `codex_messages` (the lines an app-server prints, the turn, the settings): built and run 60 s with libFuzzer (76 940 runs, no crash).

## 7. Left (from sections 1–5)

Warm process reuse; compaction (`thread/compact/start`, `context.compacted` after a compaction item is handled but nothing starts one); images in and out; MCP mounts, tool scope, integrations, guest and shell-off turns, native skill denials, bot box and Team Cloud homes; `codex exec` background text; split prompts (`systemStable`, `systemVolatile`, roster, layout; a receipt that carries them is refused); launch slots; session rebuild from `recoveryText`; the login race retry and plan-model hiding; model catalog, identity and rate-limit reads (`engine/codex_catalog.rs` exists, not called); rollout `unsupported call` notices; `turn.progress` for patches; MCP app-access forms and elicitation forms (declined with a notice instead of opening a form card); the Custom approval level (refused); a `CODEX_HOME` holding `auth.json`, plan, managed and endpoint sign-in modes (refused); a model id naming a provider other than openai, ollama or lmstudio (refused); a CLI setting that carries arguments (refused); any turn field the driver does not honor (refused whole by `Turn::parse`); computing the augmented `PATH`.

## 8. Deviations from Node

- Rust never answers a permission request by itself, not even at the Full level. Node's safety floor can answer some; that code lives in the binary crate and is not reachable from this module. A request in Full mode therefore waits for the caller (or its 15-minute timeout, which denies).
- A line that is JSON but not an object, or a `method` that is not a string, is ignored; Node throws inside its line handler.
- After a relaunch, a request opened by the earlier attempt cannot be answered (`respond` says unavailable).
- A stdout line over 64 MiB settles the turn with a protocol error; Node has no cap.
- Receipt files hold the same fields; key order differs.
- Time zone names come from the system tables (`Asia/Ho_Chi_Minh`); Node prints ICU's older alias for some zones (`Asia/Saigon`), so a usage-limit message can name the zone differently on those machines.
- Regular expressions: Node's `/i` folds Unicode case in its own way; Rust's differs for a few characters (Kelvin sign). Previews of tool input order integer-like object keys first in Node, in insertion order here.
- Signal names are limited to a fixed table; others print as `SIG<number>`.
- The environment's `OMB_ENGINE_TAG` is accepted by `Host` but not compared against Node.
- The spawned process's working directory is not compared (the fake does not report it).

## Review

Review found two faults the scenarios do not reach, both pinned in `codex::tests` and seen failing first: two turns sent at once on one conversation both started, because the check and the claim were apart; and a turn whose caller dropped its handle never ended if it was waiting to retry.
