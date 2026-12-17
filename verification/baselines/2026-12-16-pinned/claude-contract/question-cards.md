# Claude question cards (`AskUserQuestion`, `ask_user`)

Base: `e0e74976` (rust/candidate). Oracle: pinned `0674580efe916bd6853dcaa52ec452f4b052f10b`. Default build, `OMB_CLAUDE_DISPATCH=1`.

## What the pin does, and where it differs from the brief

The brief asked for a 15 minute timeout and refusal on Stop. The pin does neither for questions:

- `server/drivers/claude-asks.ts`: the 15 minute timer is armed only when `kind !== "question"`. A question never expires.
- On Stop, abort or turn end the driver answers the engine `behavior: "answer"`, message `OpenMausBot: the turn is ending — wrap up.`, and `shouldSettleRequestCard` leaves a persistent question card open. A later answer is queued as a new message (`deliverLateQuestionAnswer`).

The dispatch follows the pin: no timeout, and a question still open at Stop stays open (`request.resolved` `behavior: answer`, `source: system`) with the task left `waiting-on-you`, not busy.

## What changed

- `claude_dispatch/questions.rs` (new): the `AskUserQuestion` / `ask_user` parsing, caps and answer reading from `shared/ask-question.ts`, and the `ask_user` input schema.
- `claude_dispatch/asks.rs`: native `AskUserQuestion` becomes a card (it was denied); the `ogb` MCP server (`initialize`, `tools/list`, `tools/call ask_user`, notifications); no timeout; a question left open at Stop.
- `claude_dispatch/control.rs`, `claude_dispatch.rs`: an `answer` vote only reaches a question, an allow/deny only a permission; `dismiss` before an answer is a 409; the task keeps `waiting-on-you` after Stop.
- Outside the area the brief named, all one-line:
  - `engine/claude_stream.rs`: `EngineControl::McpMessage` (the SDK sends `ask_user` as `mcp_message`).
  - `workspace/claude_turn.rs`: routes `McpMessage` to the asks, and answers it with the old error where there are none.
  - `workspace/history.rs` `pending_turn` and `workspace/history/stop.rs`: accept an options card of `requestType` `question` as the turn's leaf. Without it the next row, and Stop's settlement, fail with `lost live reply ownership` once a question card exists. `history.rs` gains no row appender.

## Results

| Check | Result | Log |
| --- | --- | --- |
| Red: the new differential against the sources of `e0e74976` | fails: the card never appears | `question-cards-red.log` |
| Green: 4 differentials (question cards, permission cards, auto verdicts, stricter-than-Node) at the final source | 4/4 | `question-cards-green.log` |
| Mutants | 7/7 killed, control passes | `question-cards-mutants.log` |
| `cargo fmt --check`; clippy `-D warnings`, default and `contract-fixture`; `questions` and `claude_dispatch` unit tests, both builds | clean; 2 and 36 passed | `question-cards-final.log` |
| Full `cargo test` and `--features contract-fixture` | not green: see below | `question-cards-commands.log` |

Mutants and the test that killed each: `stop-settles-the-card` (Stop answers the card), `words-and-votes-interchangeable` (a deny reaches a question), `duplicate-labels-kept`, `dismiss-accepted-before-answer`, `task-idle-after-stop` and `question-leaf-not-owned` (all by an assertion of the question differential), and `schema-check-off` (killed by the test's 600 s timeout: Node refuses the call before any card, so with the check off the rig waits for a card that never comes; a hang, not an assertion).

The differential compares: the `request.opened` / `request.resolved` events, the card as appended and as settled, the engine's answer for each of 7 cases (native with duplicate labels, over-long labels, an empty question and a free-text answer; an `Answers (JSON)` answer; `ask_user` with choices, several questions and multi-select; an empty answer), the refusal of a native call with no question and of `ask_user` with no question, the decision journal, the task activity, and a Stop with a card open (a `deny` and a `dismiss` against it).

## Run on a loaded machine

The machine's load average was about 50 from other sessions' builds. The run that produced the green and mutant logs raised harness waits in the working tree and restored them afterwards (the committed test file carries none): the 20 s fixture and server boot waits to 180 s, `fetch` 5 s to 60 s, the `waitFor` and SSE `until` defaults, three 5 s waits, `turnLaunch` 3 s to 60 s, test timeouts 90 s to 600 s, and the 8 s `claude --version` probe in `probe.rs` to 120 s. No assertion was changed. Without it the existing Ask-mode permission test also fails here (the 3 s relaunch wait), so this is the environment.

## Not green, and not caused by this change as far as I can tell

`cargo test` without `contract-fixture` and with it, each with `non_regular_catalog_and_stage_limit_fail` skipped: it hung for 37 minutes on a FIFO in `registry::write::departments` (untouched; it passes alone). Failing in both: `scales_on_the_inputs_that_used_to_stall_the_node_server` (timing), `claude_runner_renews_only_on_reply_activity_and_bounds_exit` (a 500 ms watchdog around `sleep .3`), `reads_a_pinned_inline_workspace…`, `resume_uses_the_client_config…`, `workspace_settings_fields…` ("verification server did not become ready"), `mounted_servers_and_internal_routes…` (the 20 s fixture kill). Each still fails when run alone on this machine. I did not run them on `e0e74976`, so "not caused by this change" rests on the error text, not on a base run. The first full run was also missing `OMB_VERIFY_UPSTREAM_SOURCE` (my script); the logged run has it.

## Left open

- A late answer after Stop. Node queues it as a new message (`deliverLateQuestionAnswer`); the dispatch answers `unavailable` and drops it. The differential asserts both values.
- `answeredBy` on a settled card (Node writes `{kind: "loopback"}`); the permission cards lack it too. Asserted on both sides.
- The engine is not told `OpenMausBot: the turn is ending — wrap up.` on Stop; the process is cancelled instead.
- Nobody has run it against the real Claude CLI. `ask_user` arguments are checked against the tool's schema, but the refusal text is not the MCP SDK's.
- A question holds the turn open only up to the turn deadline when nothing watches the turn, like a permission card; under the production watchdog it waits.
- One open ask per turn (as before).
- `verification/deviation-registry.md` still lists the question cards as a gap, and two ask-grants rows as "Not merged" though they are in `0b7fba80`. Not edited: outside this change's area.
