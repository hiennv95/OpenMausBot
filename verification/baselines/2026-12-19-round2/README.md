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

## Additional integrated units

- d664c807 (agent9fdcd127): phone status/discovery, authenticated per-turn
  claims and native-tool argv. Five behavior mutants caught. The combined
  default release completed actual fake-CLI -> MCP -> fake-ADB turns and exact
  prompt/argv comparisons (phone-release.* and native-tools-release.*).
  Data remains unmounted; phone actions beyond status and USB takeover are open.
- db14ef71 (agenta6fd114c): profile edits match pinned Node on formats2/3,
  including validation, SSE, persistence, SOUL/history, restart and Node reopen.
  Four behavior mutants caught. Combined release: profile-release.log (2/2).
  Companion and surrogate-boundary truncation remain unverified; a subsequent
  BOM/NEL history fix has separate red/green/mutant evidence in
  ../2026-12-19-profile-whitespace/. Evidence: ../2026-12-19-profile-followup/.
- phone-profile-release-build.log: serialized default release build, jobs4.
  phone-mcp-tests.log retains an integration fixture-launch failure: clearing
  PATH to /usr/bin:/bin hid the installed Node executable. Rerun must set
  OMB_TEST_NODE to its absolute path; no assertion was changed.

## Parallel work still in progress

- Deletion: format2/3 dispatch-on/off, default bot, group references, crash
  recovery and active/queued lifecycle. A strict active-delete assertion exposed
  missing native/runtime event log finalization; the agent is porting actual
  writers rather than creating placeholder files or removing the assertion.
- Creation: Node defaults, validation, settings and greetings after the verified
  profile handoff.
- Phone MCP: functional fake-adb status/discovery with per-turn claim authority,
  stale/revoked tokens and contention, actual fake CLI tool invocation and
  native-tool flags. Data MCP remains an explicit gap.

All work uses isolated fixtures, pinned Node, fake CLI/devices/tokens. Dispatch
stays opt-in; #9726 remains open. No real Claude service, credentials or keychain.

## Checkpoint verification

- 29ad8609 matches Node's BOM and NEL profile history handling. The old
  behavior fails both layout differentials. The restored release passes both,
  and the test catches a mutant that treats NEL as whitespace.
- c2bb09bf matches Node's fake ADB startup diagnostic. The old generic message
  fails the differential and is caught again as a mutant. The merged MCP
  suites pass 8/8 with an absolute Node path (phone-mcp-errors-tests.log).
- 6c4fe730 captures real DuckDB results from pinned Node using synthetic data.
  The Rust Data probe still returns 503. See ../../data-read-dependency-audit.md.
- The full default cargo test suite, Clippy, and repository lint pass. The
  release reruns pass 6/6 dispatch checks and 2/2 branch checks.
- Bot creation, deletion, turn journals, and conversation edit/retry remain
  in separate worktrees pending verification.
