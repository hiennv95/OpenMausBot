# Community packages and the Data workspace merged into the base branch, 24 December 2026

Tested code: `e07350170` (base `58b34e75b`, E5 `003cef72d`, E9 `2f460e646`). macOS arm64 only.

| Check | Result |
| --- | --- |
| `cargo fmt --check`; Clippy with no features, `data`, `contract-fixture` and all features, warnings as errors; oxlint on `backend/rust/tests` and `verification` | clean |
| `./test-without-node.sh` | 663 passed, 0 failed, 15 ignored |
| `./test-without-node.sh --features data` | 690 passed, 0 failed, 15 ignored |
| Against pinned Node, 519 tests: community-packages, desktop-readiness, task-writes, bot-arrive, move-freeze, cloud-send-*, move-chats-*, agents-*, coordinate-*, coordinator-*, handoff-*, runtime-* | 427 passed at first; the other 92 passed in later runs, see below |

- The 92 were all in `coordinate-input`, `runtime-coordinator`, `runtime-envelope`, `runtime-record` and `runtime-wake`, which need `cargo build --release --examples`. After that build, 90 passed.
- The last 2, in `runtime-wake`, wrote a debug file to a folder that exists on one machine only. The commit that adds this file removes that line; the 18 `runtime-wake` tests then pass. No backend code changed after `e07350170`.
- Conflicts were only in the export lists of `registry.rs` and `registry/write.rs`; both sides were kept.
- Not run: the other differential tests, the tests in `backend/rust/tests/needs-node.txt`, `cargo deny`, Linux and Windows.

Settled by the owner on 24 December 2026: a commit that passed its tests is not tested again. Changed or newly merged code is.
