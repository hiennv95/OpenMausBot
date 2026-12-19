# Pinned Node parity delivery status

This records the first partial delivery at `cacc4650`. Exact backend parity is
not complete. The original PR https://github.com/hiennv95/OpenMausBot/pull/1
was closed at the user's request; the user then authorized the local merge and
push of `cacc4650` to `codex/rust-backend-replay-baseline`. No replacement PR
was created. Later work is recorded in `../2026-12-19-round2/README.md`.

Work started from local `codex/rust-backend-replay-baseline` at `2be111d3` after
reading its log. That local base already contained 12 commits beyond the remote
base `089e0190`, including the isolation decision and prior release/Android
verification. They were inherited by the first delivery. Initially only
`codex/rust-node-parity-fixes` was pushed; the subsequent base push was explicitly
authorized by the user as described above.

| Task | Commits | Red, green and mutation evidence | Remaining |
| --- | --- | --- | --- |
| 1 Memory startup | `a3948983` | `memory-red.log`, `memory-green.log`, `memory-unit-green.log`, expiry red/green; topic-omission and expired-entry-retention mutants caught. Final release differential includes Node memory capture and exact memory section. | Non-ASCII topic collation and full memory-write lifecycle remain unverified. |
| 2 Format-2 send bytes | `45d68bf0` | `format2-red.log`, `format2-green.log`, unit green; missing order/usage, wrong context model and moved askedAt mutants caught. Six byte scenarios originally green; seven stronger scenarios now compare mirror identity, raw rows, seq, restart and Node reopen (`final-bytes.log`). | Delivery-note/paste and later LLM title changes remain open. |
| 3 Steer and tool | `550329b7` plus integration follow-up | `../2026-12-19-steer/`: 200-byte/12MiB red/green, activity omission, skipped-replay helper and full-runner acknowledgement mutants. Activity is included in exact row/ancestry comparisons. Integration retains failed scheduling runs and adds persistence/file gates without removing any assertions. | Full tool detail/output patches and runtime events remain open. |
| 4 Invocation and Stop cost | `183d315f`, `b8c406f5` plus integration follow-up | `../2026-12-19-task4/`: invocation13/prompt2 goldens; token folder, timezone offset, configured path, dispatch env and zero-cost mutants. `final-invocation.json` confirms exact system prompt; cooperative Stop0 matches Node. Watchdog regression red/green and min-to-max mutant: `../2026-12-19-stop-grace/`. | Phone/data MCP servers and default dispatch flag differences (`--tools`/`--disallowedTools`) are explicit. Pinned Node actually hashes bot+NUL+thread for the hook-token folder; Rust follows that observed location. |
| 5 Android Stop label | `791c0744` | `phone-stop-native-green.log`: paired native phone frames, desktop frames and refreshed history all have Node's exact label. Behaviour mutant changing the text is caught. Setup failures are retained and not represented as a production red. | Android3.0.2 rendering was not reproduced or fixed. Wire parity is verified; the client display gap remains open. |
| 6 Lint | `0902caca` plus integration follow-up | Four requested warnings red, zero warnings green; restored thenable and unused-variable mutants rejected. Integration adds two lint-only fixes with rejected restored-code mutants. `final-lint-green.log` is repository-wide. | None for the requested warnings. |
| 7 #9726 audit | `1a69b92a`, `de4efc32`, `791c0744` | `../2026-12-19-sandbox/`: fake-only two-bot log-only Seatbelt audit, descriptor/child/env probes, fail-closed tests and two mutants; `root-audit.jsonl` records only paths/verdicts. Draft default-deny policy and real-CLI confirmation checklist are in `verification/sandbox/`. | Fixture audit only: Rust dispatch is not integrated with a per-turn sandbox or credential broker; real-CLI compatibility and actual default-deny isolation remain unproven. #9726 stays open. |
| 8 Storage recovery and mirror | `e04025b8`, `cbea6859` | Startup13 cases pass on default release (`combined-recovery-green.log`), including six Node crash cutpoints and refusal controls; half-renamed mutant caught. Mirror seven default release cases pass (`final-bytes.log`); omission, propagated shadow failure and rows-off mutants caught. | Wider migrations, absent/v1/corrupt mirror rebuild, idle retry/checkpoint/replaced-DB lifecycle, and the other readiness groups remain open. |

## Preserved unfinished work outside this PR

The three subagents stopped when the workspace reported credit exhaustion.
Their work has not been presented as passing:

- `9c9c21d9`, `codex/parity-conversation-branch`, `/tmp/omb-branch-task8`:
  both-layout debug differentials and a rewind mutant pass; the default release
  still violates the existing busy refusal (200 instead of409).
- `46c319ae`, `codex/bot-registry-parity`, `/tmp/omb-bot-registry`:
  valid Node-vs-Rust deletion red and an unfinished deletion transaction.
- `cf54f538`, `codex/rust-profile-followup`, `/tmp/omb-profile-followup`:
  valid profile red, preserved additional history/mirror assertions, unfinished
  prototype that does not yet compile. Creation is not implemented.

These branches are local WIP commits, excluded from the PR. Their assertions
must be preserved when work resumes. The user's existing untracked readiness
audit and task files were left untouched.

## Verification boundaries

Only isolated fixture directories and fake Claude/tokens were used. No real
Claude service, credentials or keychain were accessed. Dispatch remains opt-in
with `OMB_CLAUDE_DISPATCH=1`. Release builds were serialized and used
`CARGO_BUILD_JOBS=4`.

Failed integration logs keep their original filenames, including
`combined-dispatch-green.log` (10/11) and `final-dispatch.log` (12/13). Their
failures exposed races between the fake CLI's initial output and the HTTP steer.
The gated rerun is `final-dispatch-gated.log`; no assertion was loosened or
removed. The initial combined Cargo test also caught the Stop-grace regression;
its log is retained alongside the final run.

## Final merged checks

All commands finished successfully on the submitted source:

- Default release build (`final-release-build.log`), jobs4, no fixture feature.
- Default release dispatch differentials:13/13 (`final-dispatch-gated.log`).
- Default release byte/mirror differentials:7/7 (`final-bytes.log`).
- Registry recovery differentials:13/13 (`combined-recovery-green.log`).
- Full default `cargo test`, including invocation13/prompt2 golden tests and the
  original CPU/watchdog Stop test (`final-cargo-test.log`). Existing ignored
  platform/external-tool/helper tests remain ignored; no assertion was removed.
- `cargo clippy --all-targets -- -D warnings` (`final-clippy.log`),
  `cargo fmt -- --check` (`final-fmt.log`) and repository `pnpm lint`
  (`final-lint-green.log`).
- Default release invocation capture (`final-invocation.json`): exact full system
  prompt, configured paths, timezone and host-environment assertions pass;
  missing phone/data MCP servers and flag differences remain in the report.

The integration follow-up also fixes the two old unit-variant test patterns for
Stopped(Some/None); both now explicitly require Stopped(None), and both original
elapsed-time assertions are preserved.
