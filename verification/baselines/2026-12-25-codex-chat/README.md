# Codex chat on the Rust server (slices 1 to 4)

Status: **a bot whose model selection names a Codex instance can be chatted with on the Rust
server (with `OMB_CLAUDE_DISPATCH=1`): plain and resumed sends, usage limit, retries and crashes,
approval, question and form cards answered by the person, Stop, steer, queued follow-up, edit and
resend, every refused approval level, leftover app-server ended at start, shutdown settle, and a
real tool call through each OpenMausBot mount.** Gaps are listed under "Deviations and gaps".

## What is built

- One seam in the dispatch: a prepared turn is `Prepared::Claude` or `Prepared::Codex`
  (`claude_dispatch/prepare.rs`); `RunningTurn::run` calls `claude_dispatch/codex_turn.rs` for
  the second. Began hooks, redaction, settle, queue drain and ended hooks are the shared ones.
- The Codex turn is the driver's `Turn` (split prompt from `engine/prompt`, model and effort
  from the selection, Codex's own resume cursor, recovery text, harness mounts for agents,
  data, phone with tokens in the process environment). Driver events become the rows and
  frames of a Claude turn: tool rows with Node's `toolStep` steps (`live_step.rs`), the
  progress gate, scoped assistant item ids, usage, context window, retry lines, `notice:` rows,
  failure rows with `limitResetsAt`/`setup`/`terminal`.
- Security (issue #9726): only a level that is literally Ask, with no standing grant, starts a
  Codex turn. Others are refused before preparation, with Claude's words and status (the send
  is accepted, 202, then settles as the `error: Could not start Claude.` row).
  An explicit `approvalMode: "ask"` wins over a legacy `autoApprove: true`, as in Node.
  No code path answers a Codex approval: a card is opened for the person and only their reply (HTTP respond)
  reaches the driver. A request that cannot get a card is refused to the engine (Deny), never allowed.

## Evidence (all against pinned Node, fake app-server, own temp HOME and data dir)

Test: `backend/rust/tests/differential/codex-chat.test.mjs` (rig `codex-chat-rig.mjs`),
run with a `--features data` binary so the data mount exists as in Node:

- plain send with streamed reply and tool activity (formats 2, 3): equal (rows, frames,
  task usage, cursor, cwd, calls the fake received)
- second send resuming: lost-session path and `resume` path: equal
- usage limit: equal (TZ fixed to one zone for both servers)
- app-server crash with retry; crash on every try; turn that retries and completes: equal
  (retry jitter seconds and `delayMs` masked: random)
- refusals, both formats, levels Auto, Full access, Edits, Custom, legacy auto-approve flag,
  Ask with a standing grant: 202, user row + `error: Could not start Claude.`, and the fake
  was never started (`calls.jsonl` empty)
- signed-out: marked `todo` (known diff, below)

Final run: see "Counts" at the end.

Red first: each scenario was written before `codex_turn.rs`; the first runs failed on the
refusal row (a Codex bot got Claude's refusal) and then, one by one, on the diffs fixed here:
missing `step` on tool rows, un-scoped item ids, missing progress frame, `task.usage`, the
pictures sentence of the prompt, harness mounts/exclude list, `limitResetsAt`, `notice:` rows,
activity rows carrying a `turnId`, same item id in two turns.

## Deviations and gaps (do not hide)

1. **Signed-out**: Node marks the request `unsent: true` and writes a "Codex is signed out"
   notice row (limit-notices machinery plus extra account probes). Rust leaves the failure row
   only and rests `waiting-on-you`. Test is `todo`.
2. Mount commands: Node mounts `node` + `.ts` proxies; Rust mounts `<backend> mcp agents|data|phone`.
   Env names, tokens-in-env and the shell-environment exclude list are equal; `command`/`args` values differ.
3. `data` mount exists only in `--features data` builds.
4. Engine pictures sentence assumes a plain signed-in Codex login unless the instance `access`
   is api/custom or the model contains `::`.
5. Not ported: live-step quiet/tail output, 50 ms delta merging, warm reuse/compaction,
   warm summary, strictResume / handoff / unseen-message context paths.
6. Every approval request would need a person's answer; nothing answers by itself (not yet reachable).
7. Refusal wording `Could not start Claude.` is Claude's (the task demanded the same words).
8. Rig-only: Node and Rust run with `OMB_CODEX_SESSION_KEEP=0` (Rust has no warm reuse);
   `scripts/control-omb.ts` passes that variable through.
9. Thread-level and room-level inherited levels are decided by the same code but have no scenario.

## Slices 2 to 4

- Cards (`asks.rs` `codex_open`/`codex_resolved`): Node's card shape for command and app approval,
  question, MCP form and MCP tool elicitation; answered allowed, denied, denied in words, answered,
  allowed and remembered (`rememberCommand`, saved allowlist file compared), denied with the box ticked.
  A declinable question card also accepts a deny (as Node: outcome `rejected`).
- Controls: Stop while streaming, with each card kind open, and before the app-server answered;
  steer (`Steering::deliver`, shared with Claude), queued follow-up, edit and resend. A stopped turn
  carries the engine's completion (`LiveOutcome::Interrupted`) so the digest lists tools and usage as Node's.
- Lifetime (`codex-chat-lifetime.test.mjs`, Rust only: Node resumes a turn cut by a restart, a registered
  deviation): SIGTERM mid-turn settles it as interrupted with the restart notice and leaves no app-server;
  after SIGKILL the app-server survives and is ended at the next start through the runner record
  (`RunnerGroup::leader`). A lost session rebuilt from the chat is the "second send resuming" scenario.
- Tools (`codex-chat-tools.test.mjs`): the mounts command/args/env are read from the running app-server
  and spoken to over stdio; `agents.list_bots`, `data.data_describe`, `openmausbot_phone.status` answer
  as Node does, and no token is in the app-server's arguments. The fake's own MCP start
  (`FAKE_CODEX_MCP_START`) lists every mount's tools: equal.

Red first: the card, Stop, steer, queue, edit and mount scenarios were written before the code; they
failed on the missing cards (turn hung or ended `ok:false`), `lost live reply ownership` for a card row
without turnId, the stop digest (tools, usage, `requestMessageId`), `deny` on a question card
(`unavailable`) and a Stop racing the second tool row (test fixed to wait for both rows).
The review-fix scenarios (credentials in tool input and error text) were not run red.

## Deviations and gaps (all)

1. Signed-out: `todo` (Node marks the request unsent and writes a sign-in notice).
2. Mount command/args differ (Node `node` + `.ts`; Rust `<backend> mcp agents|data|phone`); env names equal.
3. `data` mount only in `--features data` builds.
4. Pictures sentence assumes a plain signed-in login unless access is api/custom or the model has `::`.
5. Not ported: live-step tail, delta merging, warm reuse/compaction, strictResume/handoff/unseen context.
6. Remembered for the session: the driver never offers it, so there is no Codex equivalent; only the
   saved command allowlist is supported. Node's automatic approvals from saved grants and the bot's own
   files are deliberately not ported: nothing answers an approval but the person.
7. Failure rows: Node writes one per `runtime.error`; Rust writes one at settle with the latest error, and
   drops it when the turn then completes. A `runtime.error` after the person's Stop writes no row; no fake
   mode produces that sequence, so it is unproven.
8. Image attachments (`<attached-image>` tags) are not turned into native input (todo scenario;
   registered gap `blockedBy images`).
9. Seeded Claude cursor (todo): pinned Node runs such a seeded thread in the data folder with a null task
   folder; Rust gives it its task folder. Switching the model of a conversation has no write route on the
   Rust server, so Claude -> Codex -> Claude could only be checked as "Codex send after a Claude cursor".
10. Node mounts agents with `default_tools_approval_mode="approve"` and Rust copies it: Codex itself
    skips approval for the agents tools, as in Node.
11. Refusal wording `Could not start Claude.` is Claude's, by instruction.
12. Rig: `OMB_CODEX_SESSION_KEEP=0` on both sides.
13. Thread- and room-level inherited levels use the same decision code but have no scenario.
14. A stop before the app-server answers: rows equal; the 20 s run time is the server waiting for the
    delayed `initialize` to be abandoned.

## Files touched outside the new code

`workspace/history.rs` (Completion `context_window`/`previewed`; failure row facts; bounded `complete_tool`
and `previewed_tools`; `LiveOutcome::Interrupted`; `pending_turn`/`settle_turn` accept a turnId-less card row;
digest `requestMessageId` with tools), `workspace/fixture_turn/{live,room}.rs` (match arms),
`workspace/claude_dispatch/{steer,control,asks}.rs`, `engine/probe_process.rs` (`RunnerGroup::leader`),
`workspace/claude_turn.rs`, `history/model_tests.rs`, `registry/write/bots.rs`, `engine/claude_invocation/*`,
`engine/prompt*`, `scripts/control-omb.ts`, `codex/instructions.rs`. `main.rs` untouched.

## Counts

Commands: node tests as in `docs/verification/README.md` (`node verification/with-upstream.mjs node --test <file>`
with the default-feature binary; the three Codex files with a `--features data` binary); cargo through
`with-upstream.mjs cargo-slot.sh cargo test --locked`.

- `codex-chat.test.mjs` + `codex-chat-lifetime.test.mjs` + `codex-chat-tools.test.mjs`, five full runs
  (formats 2 and 3): each run 84 tests, 78 pass, 0 fail, 6 todo (signed-out, image attachment, seeded Claude
  cursor; each on both formats). An earlier run had 2 failures from a test race (queued follow-up answered an
  already-answered card); fixed in the test (second card chosen by id), then 5/5 clean.
- conversation-writes 112 / 107 pass / 0 fail / 2 todo; history 22/22; agents-tools 20/20; every
  coordinate-*.test.mjs using `coordinate-edge-rig` (busy 4, capacity 6, chain 2, consult 4, faults 4,
  files-cleanup 7, files-returned 6, gone 4, held 4, levels 6, limits 2, restart 10, rework 10, status 8, stop 8)
  all pass; handoff-run 22, -edges 9, -files 6, -stop 16 pass; codex-driver 162/162.
- task-writes (contract-fixture release binary built): 78 tests, 57 pass, **4 fail**. Three are format-2 tests
  that exit with `task writes require workspace format 3`; they fail identically with an older fixture binary
  from the main checkout, so they do not come from this branch. The fourth (journal retention) passes alone and
  failed once under load. Not claimed green.
- Rust: `cargo test --locked` through the wrapper: 66 test binaries finished (lib 403 pass, bin 362 pass, rest ok):
  913 passed, 0 failed, 15 ignored. The run then sat for over 30 minutes inside `tests/workspace_backup_stage.rs`
  (two tests "running for over 60 seconds", one finished ok) and was not seen to end, so the last binaries
  after it are **not verified**.
- clippy `--all-targets -D warnings` for default, `--all-features`, `--no-default-features`, `--features data`:
  clean; oxlint `--deny-warnings .` clean; `cargo fmt --check` clean.
