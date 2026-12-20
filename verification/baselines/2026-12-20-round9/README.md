# Default release parity checkpoints

The pinned Node source is `0674580efe916bd6853dcaa52ec452f4b052f10b`. All CLI interactions use the repository fake Claude, temporary data and homes, and fake tokens.

## Phone discovery and native tool invocation

The published release at `c2598db5` passes a combined fake phone MCP and configured native-tools fixture. Both backends call fake ADB once and have the same system prompt and native tool argv. Data MCP remains unmounted. Earlier red tests and caught phone and tool mutants are in the [phone MCP evidence](../2026-12-19-phone-mcp/README.md). See the [release log](phone-native-release.log).

## Format 2 task metadata and selection with dispatch off

The default binary now serves desktop read marks, task metadata edits and task selection on Node format 2 workspaces with Claude dispatch off. The differential verifies the responses, unread flags, title and pin, inline roster and Node reopen. The release also passes seven regression checks, including the exact format 3 route allowlist. The no-write digest assertion is unchanged and all three newly admitted operations have an exact cross-origin refusal check.

- [Red](format2-metadata-red.log) shows the old release leaving the selected task, title, pin and unread state unchanged. The log from calibrating Node reopen and the initial empty-body failure are retained alongside it.
- [Release build](first-release-build.log), [eight passing differentials](format2-metadata-release.log) and [lint](metadata-lint.log).
- [Mutant](format2-metadata-mutant.diff) changes the selection method from POST to PUT. The [test catches the missing selection](format2-metadata-mutant.log).
