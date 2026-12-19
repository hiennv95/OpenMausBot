# Bot API and stored avatars

The default release build passed all seven selected differential tests against pinned Node. The run covers both Bot API key tests, three bot-creation cases and two bot-profile cases.

- `6933751b` matches Bot API switch body decoding.
- `856b5ea2` preserves stored avatars during bot creation.

See [release build](first-release-build.log), [differential run](first-release.log), [Bot API red, green and mutant](../2026-12-20-bot-api-body/README.md), and [avatar red, green and mutant](../2026-12-20-create-avatar/README.md).
