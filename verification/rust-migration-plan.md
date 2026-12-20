# Rust backend migration plan

Match the pinned Node revision in [upstream.lock](upstream.lock) on the default Rust release build. Use a Node-created workspace and compare the public responses, events, and saved state for each operation. Verify that pinned Node can reopen Rust writes. Track gaps and accepted differences in the [deviation registry](deviation-registry.md).

## Current checkpoint

The latest checkpoint covers desktop format 2 task controls with dispatch off, explicit selected Ask creation on formats 2 and 3, encrypted Companion edit and task metadata, and standalone feature and skill-sharing status. The release also verifies phone discovery and native tool invocation using fake Claude and fake ADB. The [checkpoint report](baselines/2026-12-20-round9/README.md) lists commits, tests, and remaining gaps. [Earlier evidence](baselines/2026-12-20-parallel-release/README.md) covers the previous release.

## Next work in parallel

1. Finish startup config replay. Complete the owner and client config projections from their runtime and settings sources. Publish after each real startup completion that pinned Node publishes. Use the isolated Claude fixture to prove stale cache publication and warm cache silence. Then pass the full startup comparison with complete event bodies, sequence, and reconnect cursors.
2. Finish task creation and selection. Verify implicit approval and model defaults, then handle project and working directory inputs, prepared tasks, and paired callers. Keep insert and selection atomic on both layouts. Test duplicate receipts, rollback, restart, and Node reopen.
3. Finish Companion and storage coverage. Work through the remaining paired mutations, reconnect, and standalone authority and move paths. Promote room and team operations from the contract fixtures in small changes. Verify each against pinned Node on the regular release before moving on to the remaining readiness groups.

## Release gates

Add a failing differential before each fix. Keep the green run, at least one caught behavior mutant, and the matching registry update. Use a single release build at a time with `CARGO_BUILD_JOBS=4`. Verify the 12 MiB tool-result tests and CPU watchdog after changes that touch dispatch. Pull the baseline, fast-forward merge the verified branch locally, and push to `codex/rust-backend-replay-baseline`.

Claude dispatch requires `OMB_CLAUDE_DISPATCH=1`. The [#9726 sandbox decision](sandbox-decision.md) gates default dispatch. The [Phase 1 audit](sandbox/phase1-audit.md) used fake tokens and recorded paths and verdicts. Enforced per-bot isolation and the credential broker remain open. Current verification uses fake Claude only. Data MCP remains unmounted, and the Android 3.0.2 Stop label still needs a device rendering check.
