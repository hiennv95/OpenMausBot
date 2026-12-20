# Parallel parity checkpoints

## Provider sends and notification feeds

The default release passed 11 pinned-Node differential tests, covering removed
and empty providers, opt-in dispatch, fractional notification timestamps, saved
selection, crash persistence, edit, and retry.

- `b467d619` refuses removed providers before storing a send. [Red, green, and mutant](../2026-12-20-unavailable-provider/README.md)
- `2f455446` preserves fractional notification timestamps and the clear cutoff. [Red, green, and mutant](../2026-12-20-notification-time/README.md)

See the [release build](first-build.log) and [differential run](first-release.log).
