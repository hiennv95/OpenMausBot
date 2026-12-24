# Codex chat: partial — driver prerequisites only

Status: **the conversation path for Codex bots is not built.** A Codex-selected bot still
fails on the Rust server with the Claude dispatch's refusal row ("error: Could not start
Claude."), exactly as before. No registry row changes.

## What landed

Pinned Node gives a Codex turn a *split* system prompt (stable half as the thread's developer
block, volatile half as a note ahead of the turn text, roster and section layout for
sections-only updates). The Rust driver refused such turns. It now accepts them:

- `Turn` fields `systemStable`, `systemVolatile`, `systemRoster`, `systemStableLayout`.
- Receipt fields `volatile`, `roster`, `launchedInstructions/Roster/Length`, `sections`,
  `launchedSections`, `openings`; the sections-only injection; the volatile and roster notes;
  receipt rewrite after compaction.

Evidence: eight new scenarios in `backend/rust/tests/differential/codex-driver.test.mjs`
("split prompt, ...": first turn, resumed unchanged, volatile changed, volatile cleared,
roster changed, one section changed, changed without layout, mention turn). Each plays the
same turn through pinned Node's driver and the Rust driver against the fake app-server and
compares events, argv, env, JSON-RPC calls and receipts.

Red first: before the change the Rust example refused the new turn fields.
After: `codex-driver.test.mjs` 153 tests, 153 pass, 0 fail; `cargo test --lib codex` 43 passed;
clippy `--all-targets -D warnings` (default features) clean.

Not run: clippy for the other three feature sets, oxlint, the five-times repeat, and the
other differentials listed in the task.

## Not done

- Engine seam in `claude_dispatch` (Codex instance detection, Ask-only refusal on the raw
  level, turn assembly, event sink to rows/frames, stop/steer/queue/cards via `Handle`,
  provider `codex` on runtime frames, leftover-process cleanup, shutdown settlement).
- Codex tool rows (`spoken`, `step`, digest summaries) and usage/cost fields.
- agents/phone/data tools: Node mounts them as app-server `-c mcp_servers.*` arguments,
  which the driver's thread-config stdio mounts do not reproduce; none are offered.
- Chat differentials. `backend/rust/tests/differential/codex-chat-rig.mjs` starts a Codex
  place on Node or Rust against the fake app-server; no scenarios use it yet.
- Claude to Codex switching, restart mid-turn, the per-level refusal tests.
