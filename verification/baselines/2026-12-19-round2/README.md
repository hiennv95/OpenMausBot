# Rust parity continuation

Base: cacc4650. The user requested parallel agents and local merge/push rather
than a pull request. Work proceeds on codex/rust-parity-round2 before integration
into codex/rust-backend-replay-baseline. No new PR is created.

## Verified source units

- 6b90a91f: Node memory topic metadata. Twenty pinned reference cases plus the
  existing Node-memory-capture exact prompt comparison pass; four behavior
  mutants caught. Red/green/default-release logs:
  ../2026-12-19-memory-headers/.
- 01dbe1f0 (agent8ff64b07): default-binary conversation version selection.
  Both formats pass validation, auth, failed-save atomicity, 50k-descendant
  selection, rewind/SSE/snapshot, restart, Node reopen, actual fake CLI startup,
  busy refusal and Stop. Ancestry SQL prevents oversized unselected siblings
  from exhausting the unchanged1MiB budget; oversized selected ancestry still
  refuses. Whole-thread loading and wrong-rewind mutants caught. Evidence:
  ../2026-12-19-branch/. Format2 idle writes without dispatch remain dependent
  on the pending writer-mount change; this is not a full feature-group claim.

## Combined checks for those two units

- release-build.log: default release, CARGO_BUILD_JOBS=4, serialized build.
- branch-release.log: both layout differentials pass (2/2).
- dispatch-release.log: memory corpus, dispatch opt-in, both tool-result steer
  sizes, oversized replay acknowledgement and Stop cost pass (6/6).
- lint.log and clippy.log: repository lint and denied-warning all-target checks.
- cargo-test.log: full default suite passes, including all enabled unit, integration
  and property tests; existing ignored helpers/tool-dependent tests stay ignored.

## Parallel work still in progress

- Deletion: format2/3 dispatch-on/off, default bot, group references, crash
  recovery and active/queued lifecycle. A strict active-delete assertion exposed
  missing native/runtime event log finalization; the agent is porting actual
  writers rather than creating placeholder files or removing the assertion.
- Profile/creation: profile validation, durable identity changes, mirrors/history,
  SSE and reopen, then Node creation defaults and greetings.
- Phone MCP: functional fake-adb status/discovery with per-turn claim authority,
  stale/revoked tokens and contention, actual fake CLI tool invocation and
  native-tool flags. Data MCP remains an explicit gap.

All work uses isolated fixtures, pinned Node, fake CLI/devices/tokens. Dispatch
stays opt-in; #9726 remains open. No real Claude service, credentials or keychain.
