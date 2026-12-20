# Rust backend migration plan

Match the pinned Node revision in [upstream.lock](upstream.lock) on the default Rust release build. Use a Node-created workspace and compare the public responses, events, and saved state for each operation. Verify that pinned Node can reopen Rust writes. Track gaps and accepted differences in the [deviation registry](deviation-registry.md).

## Current checkpoint

The latest checkpoint covers implicit task selection and approval settings, encrypted Companion task metadata, and encrypted read marks on formats 2 and 3. The [checkpoint report](baselines/2026-12-20-round10/README.md) lists the commits, tests, and remaining gaps. The [previous checkpoint](baselines/2026-12-20-round9/README.md) covers explicit Ask creation, encrypted Companion edit, standalone config, and fake phone MCP invocation.

## Next work in parallel

1. Finish startup config replay. Complete the owner and client config projections from their runtime and settings sources. Publish after each real startup completion that pinned Node publishes. Use the isolated Claude fixture to prove stale cache publication and warm cache silence. Then pass the full startup comparison with complete event bodies, sequence, and reconnect cursors.
2. Finish task creation and selection. Resolve the saved new-thread model against provider availability as Node does. Then handle project and working directory inputs, prepared tasks, and paired callers. Keep insert and selection atomic on both layouts. Test duplicate receipts, rollback, restart, and Node reopen.
3. Finish Companion and storage coverage. Work through the remaining paired mutations, reconnect, and standalone authority and move paths. Promote room and team operations from the contract fixtures in small changes. Verify each against pinned Node on the regular release before moving on to the remaining readiness groups.

## Release gates

Add a failing differential before each fix. Keep the green run, at least one caught behavior mutant, and the matching registry update. Use a single release build at a time with `CARGO_BUILD_JOBS=4`. Verify the 12 MiB tool-result tests and CPU watchdog after changes that touch dispatch. Pull the baseline, fast-forward merge the verified branch locally, and push to `codex/rust-backend-replay-baseline`.

Claude dispatch requires `OMB_CLAUDE_DISPATCH=1`. The [#9726 sandbox decision](sandbox-decision.md) gates default dispatch. The [Phase 1 audit](sandbox/phase1-audit.md) used fake tokens and recorded paths and verdicts. Enforced per-bot isolation and the credential broker remain open. Current verification uses fake Claude only. Data MCP remains unmounted, and the Android 3.0.2 Stop label still needs a device rendering check.
