# Bounded canonical/native logging slice

Pinned Node reference: `0674580efe916bd6853dcaa52ec452f4b052f10b`, `server/harness/bus.ts`, `server/drivers/native.ts` and `server/thread-log-rotation.ts`.

Rust now writes canonical runtime events and actual SDK-facing native input/output frames. It excludes native content deltas and control-plane messages, abbreviates inline image/base64 data, and applies the existing recursive credential-key/credential-shape scrubber plus invocation-held secret values before writing. Files use existing private directory helpers, NOFOLLOW, close-on-exec and regular/private/single-link checks. Per-record memory is capped at 4 MiB; there is no retained event queue. Rotation streams through a fixed 16 KiB buffer.

The configured cap is `threads.eventLogMaxBytes`, otherwise 256 MiB. A missing/unreadable/invalid config falls back to that default. Above the cap, rotation retains the newest half starting after a newline. As in Node, a window with no complete following record leaves the file unchanged: a single record can exceed a configured cap rather than being split. Frames beyond the 4 MiB record bound are omitted; large native frames are not yet qualified against Node.

This verifies a projection, not full journal parity. The fake-CLI differential compares the ordered lifecycle event types/provider and SDK-native user/init/assistant/result sequence, and asserts credential-shaped text is absent. It does not qualify timestamps, all payload fields, delta coalescing, async queue/drop warnings, session-close records or retained/warm sessions. The original full active-deletion differential remains red because Node's retained-session shutdown recreates deleted native/event logs; no records or files are synthesized to imitate it.

Evidence:

- `journal-red.log`: the default release has no canonical journal.
- `journal-debug-green.log`, `journal-final-unit-green.log`: normal-turn projection, held/key redaction, inline image abbreviation, private mode and whole-record rotation.
- `final-release-green.log`: 8 selected default-release checks, including normal journals, idle deletion, active Stop/queue settlement, both tool-result sizes and skipped-replay acknowledgement.
- `mutant-native.log`: removing the raw reader hook loses the assistant native record.
- `mutant-held.log`: omitting held-value scrubbing exposes the opaque fake value.
- `clippy-green.log`: all targets/features with warnings denied.

The last source pass also extends journal-held values to every secret-named invocation environment entry and uses UTF-16 length for Node's inline-data thresholds. Unit and debug checks cover that source; the integrating branch must rerun its combined default release after cherry-picking.
