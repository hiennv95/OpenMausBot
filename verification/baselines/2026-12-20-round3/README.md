The default release was built serially with four Cargo jobs. The combined
fixtures use pinned Node, fake Claude, temporary workspaces, and fake tokens.
Claude dispatch remains opt-in under #9726.

- Idle bot deletion works on format 2 and 3 when dispatch is off. The active
  Stop and queue cleanup guard and ordinary turn journal comparison are
  required checks. Both full active-delete artifact assertions still run as
  TODO because Node recreates the journals when its retained engine closes.
  The original red runs and seven caught mutants are in
  ../2026-12-19-bot-registry/.
- Desktop edit and automation retry run on the default binary with dispatch
  enabled. The four reference comparisons, missing-route red and both caught
  mutants are documented in ../2026-12-19-edit-retry/.
- The first integration opened unrelated write routes on format 2 when
  dispatch was off. desktop-red.log records the unchanged desktop test
  catching this. The fix mounts only deletion on that path. desktop-green.log
  passes both layouts. The previously built broad-mount binary reproduces
  the same assertion failure in mutant-wide-mount.log.
- task-release.log records eight passed branch, edit/retry and Bot API checks
  before narrowing the format 2 dispatch-off mount. These tests use format 3
  or enable dispatch on format 2. The final Bot API checks are in
  ../2026-12-20-bot-api/final-release.log.

The final release dispatch run passed 12 checks with two known journal TODOs
and one opt-in RSS probe skipped. Both steer sizes and the complete 12 MiB
tool-result case pass. The Rust watchdog test, formatting, lint and all-targets
Clippy pass. See dispatch-release.log, cargo-test.log and clippy.log.
