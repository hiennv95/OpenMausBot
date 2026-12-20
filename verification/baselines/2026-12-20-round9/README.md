# Default release parity checkpoints

The pinned Node source is `0674580efe916bd6853dcaa52ec452f4b052f10b`. All CLI interactions use the repository fake Claude, temporary data and homes, and fake tokens.

## Phone discovery and native tool invocation

The published release at `c2598db5` passes a combined fake phone MCP and configured native-tools fixture. Both backends call fake ADB once and have the same system prompt and native tool argv. Data MCP remains unmounted. Earlier red tests and caught phone and tool mutants are in the [phone MCP evidence](../2026-12-19-phone-mcp/README.md). See the [release log](phone-native-release.log).

## Format 2 task metadata and selection with dispatch off

The default binary now serves desktop read marks, task metadata edits and task selection on Node format 2 workspaces with Claude dispatch off. The differential verifies the responses, unread flags, title and pin, inline roster and Node reopen. The release also passes seven regression checks, including the exact format 3 route allowlist. The no-write digest assertion is unchanged and all three newly admitted operations have an exact cross-origin refusal check.

- [Red](format2-metadata-red.log) shows the old release leaving the selected task, title, pin and unread state unchanged. The log from calibrating Node reopen and the initial empty-body failure are retained alongside it.
- [Release build](first-release-build.log), [eight passing differentials](format2-metadata-release.log) and [lint](metadata-lint.log).
- [Mutant](format2-metadata-mutant.diff) changes the selection method from POST to PUT. The [test catches the missing selection](format2-metadata-mutant.log).

## Combined release

| Commit | Behavior | Red, green, and mutant evidence |
| --- | --- | --- |
| `1f6a131a` | Standalone feature config matches 15 pinned Node fields. | [Feature config](../2026-12-20-startup-feature-status/README.md) |
| `81cd48c7` | Native encrypted Companion edits use the phone's explicit thread and retain the retry receipt. | [Companion edit](../2026-12-20-companion-edit/README.md) |
| `5beb9d88` | Explicit selected Ask creation selects and creates atomically on formats 2 and 3. | [Task creation](../2026-12-20-task-create-selected/README.md) |
| `f3c5ae40` | Encrypted Companion can rename and pin an unselected conversation on settled format 3 with dispatch off. | [Companion metadata](../2026-12-20-companion-metadata/README.md) |
| `6bf7c4d7` | Standalone skill sharing reports the saved mode only when the library is enabled. | [Skill sharing](../2026-12-20-skill-sharing-status/README.md) |

The [second release run](second-release.log) passed nine checks, including the 12 MiB tool result with and without a steer. The [third release run](third-release.log) passed 34 of 35 checks. The remaining format 2 creation case stopped at pinned Node startup due to a port collision. The [isolated rerun](selected-format2-release-rerun.log) uses the same release artifact.

The release passed [20 Claude runner unit tests](runner-release-unit.log), including both watchdog checks, and the [selected task crash test](selected-recovery-release.log), which covers four cut point and reopen combinations. [Repository lint](final-lint.log) passed.

The [startup replay differentials](startup-release-red.log) still fail. Pinned Node emits nine config events for the product fleet and one for an isolated Claude with a stale cache. Rust emits zero in both fixtures. The isolated warm cache emits zero on both backends. See the [migration plan](../../rust-migration-plan.md) for what remains.
