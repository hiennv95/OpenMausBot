# Search after desktop bot creation

The existing creation differential now queries /api/search for the greeting
within each newly created thread before restart. It checks the active message
and compares the complete result with pinned Node on both storage formats.

- red.log records Rust’s 404 while Node returns the greeting.
- projected-title-red.log records the first candidate getting the hit but
  returning the display title “Main” instead of the stored title “New thread”.
- green.log checks the restored default-feature binary. The new search owner
  is added from its raw roster record and existing search owners are retained.
- mutant-no-refresh.diff/log removes the registration before the live greeting
  frame. It reproduces the 404.
- The setup log records the initial isolated worktree dependency lookup failure.
  Prototype mutation and build logs are retained as well.

Inbox receives the refreshed roster through the existing follower path. The
new assertion directly verifies search, with no independent inbox comparison.
Use the default release binary via OMB_RUST_DISPATCH_BIN and select
“bot creation without smart setup” in
backend/rust/tests/differential/conversation-writes.test.mjs through
verification/with-upstream.mjs. No real CLI or credentials are used.

The combined default release passes all five creation checks, including
format 2 with dispatch off. The existing search differential also passes on
that release. See combined-release.log and search-regression-release.log.
