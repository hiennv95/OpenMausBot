# Bot API and stored avatars

The default release build passed all seven selected differential tests against pinned Node. The run covers both Bot API key tests, three bot-creation cases and two bot-profile cases.

- `6933751b` matches Bot API switch body decoding.
- `856b5ea2` preserves stored avatars during bot creation.

See [release build](first-release-build.log), [differential run](first-release.log), [Bot API red, green and mutant](../2026-12-20-bot-api-body/README.md), and [avatar red, green and mutant](../2026-12-20-create-avatar/README.md).

# Conversation links and Claude dispatch regression checks

The default release passed nine pinned-Node differential tests. They cover automatic links on formats 2 and 3, opt-in dispatch, the phone's Stop label, Stop cost, a 12 MiB tool result, steer with 200-byte and 12 MiB results, and skipped-replay acknowledgement. The two CPU watchdog tests passed on the debug test target. Lint passed.

See [release build](link-release-build.log), [differential run](link-release.log), [watchdog run](watchdog.log), [lint](lint.log), and [task-link red, green and mutant](../2026-12-20-task-link/README.md).
