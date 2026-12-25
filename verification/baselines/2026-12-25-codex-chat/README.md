# Codex chat: plain chat on the Rust server (slice 1 of 4)

Status: **a bot whose model selection names a Codex instance can be chatted with on the Rust
server (with `OMB_CLAUDE_DISPATCH=1`) for plain sends, resumed sends, signed-out (partly),
usage limit, retries and crashes, and every refused approval level.** Controls (approval,
question and form cards, Stop, steer, queue, edit), lifetime (leftover process, shutdown,
restart, lost session, image attachment, Claude -> Codex -> Claude switching) and the
OpenMausBot tools through the dispatch are **not verified** (see "Not done").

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
  No code path answers a Codex approval; no request is handled in this slice at all.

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

## Not done (slices 2-4)

Controls: Stop while streaming / with a card open, steer, queued follow-up, edit and resend,
approval cards (allowed, denied, remembered), question card, elicitation card.
Lifetime: leftover Codex process at next start, shutdown settle, restart mid-turn, lost
session rebuilt from the chat (only the driver-level rebuild is covered), image attachment,
Claude -> Codex -> Claude. Tools: mounts are wired and equal in argv/env but no tool call is
exercised through a conversation. Because approval requests are not handled, a Codex turn
that asks for approval is not supported yet.

## Files touched outside the new code

`workspace/history.rs` (Completion gains `context_window`/`previewed`; failure row facts;
`complete_tool` scoped by turn; unscoped `turnId` dropped), `workspace/claude_turn.rs` and
`history/model_tests.rs` (constructors), `registry/write/bots.rs` (`note_bot_thread_usage_in`,
`confirm_bot_turn_cursor` public), `engine/claude_invocation/*` (public helpers),
`engine/prompt*` (images section, layout/roster), `scripts/control-omb.ts` (one env name),
`codex/instructions.rs` (a clippy fix).

## Counts

- `codex-chat.test.mjs` (data-feature binary), five runs: 28 tests, 26 pass, 0 fail, 2 todo
  (signed-out, formats 2 and 3), every run.
- Other differentials (default-feature binary): conversation-writes 112 tests / 107 pass / 0 fail /
  2 todo (+ skipped, as before); history 22/22; agents-tools 20/20; every coordinate-*.test.mjs that
  uses `coordinate-edge-rig` (busy 4, capacity 6, chain 2, consult 4, faults 4, files-cleanup 7,
  files-returned and the rest, held 4, levels 6, limits 2, restart 10, rework 10, status 8, stop 8)
  all pass; handoff-run 22, -edges 9, -files 6, -stop 16 all pass; codex-driver 162/162.
- task-writes: **not verified**. 12 tests fail to start (`spawn .../target/contract-fixture/release/omb-backend
  ENOENT`): they need the contract-fixture release build, which was not built here. No test ran
  and failed on an assertion.
- Rust: `cargo test --locked` through `verification/with-upstream.mjs`: lib 401 passed, 0 failed,
  4 ignored; bin 362 passed; all integration test binaries ok. (Without the wrapper 31 upstream-needing
  tests fail by design.)
- clippy `--all-targets -D warnings`: default, `--all-features`, `--no-default-features`,
  `--features data` clean; oxlint `--deny-warnings .` clean; `cargo fmt --check` clean.
