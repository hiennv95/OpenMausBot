# Bot API and stored avatars

The default release build passed all seven selected differential tests against pinned Node. The run covers both Bot API key tests, three bot-creation cases and two bot-profile cases.

- `6933751b` matches Bot API switch body decoding.
- `856b5ea2` preserves stored avatars during bot creation.

See [release build](first-release-build.log), [differential run](first-release.log), [Bot API red, green and mutant](../2026-12-20-bot-api-body/README.md), and [avatar red, green and mutant](../2026-12-20-create-avatar/README.md).

# Conversation links and Claude dispatch regression checks

The default release passed nine pinned-Node differential tests. They cover automatic links on formats 2 and 3, opt-in dispatch, the phone's Stop label, Stop cost, a 12 MiB tool result, steer with 200-byte and 12 MiB results, and skipped-replay acknowledgement. The two CPU watchdog tests passed on the debug test target. Lint passed.

See [release build](link-release-build.log), [differential run](link-release.log), [watchdog run](watchdog.log), [lint](lint.log), and [task-link red, green and mutant](../2026-12-20-task-link/README.md).

# Bot API body limit and bundled Claude startup cache

The default release passed three differentials against pinned Node, including the two desktop Bot API key tests and startup refresh of a stale bundled Claude catalog. Full startup SSE replay is still red.

See [release build](cache-release-build.log), [differential run](cache-release.log), [Bot API limit red, green and mutant](../2026-12-20-bot-api-limit/README.md), and [Claude cache red, green and mutant](../2026-12-20-claude-cache/README.md).

The invocation, prompt, and startup catalog Rust tests passed 18/18 through the pinned Node launcher. The first run reached 17 passing tests before the catalog oracle required the launcher.

See [pinned unit run](engine-unit-pinned.log) and [initial setup run](engine-unit.log).

# Bot checks and unopened conversation snapshots

Eleven default release differentials passed against pinned Node. The run covers
safety-floor configuration, Claude Ask verdicts, snapshot tail paging and
retention of older person lines, ordinary bot creation, and invalid or
unsupported approval settings during bot creation.

See [release build](snapshot-release-build.log), [differential run](snapshot-release.log),
[Ask safety-floor evidence](../2026-12-20-safety-floor-projection/README.md),
[snapshot evidence](../2026-12-20-snapshot-tail/README.md), and
[creation approval evidence](../2026-12-20-create-approval/README.md).

# Snooze wake and dispatch checks

The default release passed all eleven selected differentials with pinned Node.
They cover snooze wake and expiry, links, phone Stop, 200-byte and 12 MiB steer,
a 12 MiB tool result, and skipped-replay acknowledgement.

See [release build](wake-release-build.log), [differential run](wake-release.log),
and [snooze red, green and mutant](../2026-12-20-snooze-wake/README.md).
Clippy passed on all targets with the contract fixture enabled after the
remaining fixture callers supplied the new argument. See [initial
compiler diagnostics](clippy-contract-first.log) and [passing
Clippy run](clippy-contract.log).

# Final regression runs

The default release passed four further snapshot and reconnect differentials
across formats 2 and 3. See [snapshot regressions](snapshot-regressions.log).

The default Rust test matrix finished with 439 passing, zero failing, and 11
ignored across its target summaries. The first run stopped at phone discovery
because its isolated PATH could not locate Node. The second run supplied the
absolute Node 26 executable, passed all five phone tests with fixture ADB, and
completed the remaining targets. Nested fixture subprocess totals are excluded.

See [initial suite](full-default-unit.log), [remaining test targets](full-default-unit-resume.log),
and [documentation tests](full-default-doc.log).
