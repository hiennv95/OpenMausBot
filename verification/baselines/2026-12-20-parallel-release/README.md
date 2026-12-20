# Parallel parity checkpoints

## Provider sends and notification feeds

The default release passed 11 pinned-Node differential tests, covering removed
and empty providers, opt-in dispatch, fractional notification timestamps, saved
selection, crash persistence, edit, and retry.

- `b467d619` refuses removed providers before storing a send. [Red, green, and mutant](../2026-12-20-unavailable-provider/README.md)
- `2f455446` preserves fractional notification timestamps and the clear cutoff. [Red, green, and mutant](../2026-12-20-notification-time/README.md)

See the [release build](first-build.log) and [differential run](first-release.log).

## Helper status and unselected Ask task creation

The regular release passed 13 differential cases for helper status, scoped
startup behavior, snapshots, and format 3 task creation. The same release
passed the deployment allowlist rerun. The first combined run exposed four
already shipped routes missing from the test's expected list. The updated test
continues to compare the full exact route set, expects the new task endpoint to
reject an incomplete request, and compares workspace digests.

- `104b7f85` projects decision and extraction config status. [Red, green, and mutant](../2026-12-20-helper-status/README.md)
- `efba64bb` mounts the existing unselected Ask task write for format 3. [Red, green, and mutant](../2026-12-20-task-create/README.md)

See the [release build](second-build.log), [combined run](second-release.log),
[allowlist rerun](../2026-12-20-task-create/allowlist-green.log),
[pinned Rust settings tests](settings-status-unit.log), and [Clippy](clippy.log).

## Literal notification read IDs

The regular release passed four differentials, including literal notification ID
validation, fractional timestamps, saved selection, and desktop write
switchback. Invalid encoded and malformed IDs do not change the feed.

- `053c4fd2` matches the literal notification ID route. [Red, green, and mutant](../2026-12-20-notification-id/README.md)

See the [release build](third-build.log) and [differential run](third-release.log).

## Inline task creation and image settings

The default release passed 23 pinned-Node differential cases. The run covers
unselected Ask creation and retries on formats 2 and 3, standalone helper and
image settings, format 2 byte comparisons, and default desktop readiness.

- `32fca4bb` projects standalone image generation settings. [Red, green, and mutant](../2026-12-20-image-status/README.md)
- `4e576b11` enables unselected Ask creation on format 2. [Red, green, and mutant](../2026-12-20-task-create-inline/README.md)

See the [release build](fourth-build.log), [differential run](fourth-release.log),
[237 passing binary tests](default-bin-unit.log), [two video status tests](video-unit.log),
and [Clippy](final-clippy.log). The separate [full startup replay](full-startup-replay-red.log)
still records nine Node config events and zero Rust config events with matching
Claude model catalogs.
