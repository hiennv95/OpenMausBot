# Bot lifecycle qualification against pinned Node

Reference: `0674580efe916bd6853dcaa52ec452f4b052f10b`. Fixtures use only the fake Claude CLI, temporary homes and fake tokens. All Rust binaries use default features; dispatch remains opt-in. Release builds are serialized with the team and use `CARGO_BUILD_JOBS=4`.

## Verified deletion scope

The default release deletes an idle ordinary bot on format 2 and 3 without the Claude dispatch switch. It matches Node's 200/404 responses, refuses the default bot with Node's exact 409 message, publishes `bot.deleted`, removes owned messages and files, updates channel membership/default responders, preserves unrelated files, and remains deleted when Node reopens the folder. The separate active-turn guard verifies cancellation settlement, queued-message removal, responses, SSE, saved rows and channel cleanup.

Format 3 uses Node's own undo schema: remove the owner rows under a tombstone, commit the pending roster hash and generation, publish the generation evidence and roster, then settle. The recovery test interrupts after the SQLite commit and after the roster rename, reopening each checkpoint with each backend. It verifies the owner, rows, tombstone, generation checks and cleared undo record.

- Initial missing-route red: `delete-red.log`.
- Format-2 dispatch-off missing-route red: `format2-dispatch-off-red.log`.
- Durable channel cleanup red: `group-delete-red.log`.
- Idle deletion default-release green: `delete-idle-release-green.log`; final combined selected checks: `final-release-green.log` (8 pass).
- Recovery green: `crash-debug-green.log`, `crash-final-green.log`.
- Mutants caught: `mutant-default.log` removes default-bot refusal; `mutant-dispatch.log` restores the dispatch-only inline writer gate; `mutant-group.log` skips durable channel cleanup; `mutant-undo.log` omits the previous owner rows from the journal; `mutant-stop.log` cancels the engine without persisting its Stop intent. Matching `.diff` files preserve each mutation.

## Explicit active-deletion gap

Both format variants of the complete active deletion differential still run all assertions, with a Node test TODO for the known journal mismatch. The separate Stop and queue settlement test is required to pass. Historical red evidence: `prompt-ack-delete-release.log` and `queue-delete-red.log` retain the exact path comparison. Node retains an interrupted CLI. When that retained session later closes during backend shutdown, its native session-close record and event-log finalization recreate `native/<thread>.ndjson` and `events/<thread>.ndjson`. Rust reaps its per-turn engine before deleting the files, so both files remain absent. No files or records are synthesized to imitate this behavior. Session reuse is outside this change and isolation remains a release gate.

`delete-debug-green*.log` are historical attempts; despite their filenames, inspect their verdicts. Early attempts also record the fixture's invalid skills manifest, later replaced with valid empty JSON before checking active turns. All assertions were retained or strengthened. The full bot-registry group is not certified: creation/profile are handled separately, and active-turn audit artifacts and broader actor/cloud/routine lifecycle cases remain unqualified.

Reproduce using the default release built from the integrated source:

```sh
OMB_RUST_DISPATCH_BIN="$PWD/backend/rust/target/release/omb-backend" \
  node verification/with-upstream.mjs node --test \
  --test-name-pattern='deleting a bot on format|deleting an active bot|Claude writes redacted canonical' \
  backend/rust/tests/differential/conversation-writes.test.mjs
```
